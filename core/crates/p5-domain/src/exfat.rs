//! exFAT images, laid out and encoded without mounting anything.
//!
//! ShadowMountPlus on a PS5 mounts a raw `.exfat` image straight off
//! external storage. Making one the usual way means formatting a file,
//! attaching it as a loop device and mounting it - which needs Linux and
//! `CAP_SYS_ADMIN`, and on Windows administrator rights. This does the same
//! job in plain file I/O: the volume is laid out in memory (which cluster
//! every file and folder gets) and then written out.
//!
//! It follows Microsoft's exFAT specification and the layout `mkfs.exfat`
//! (exfatprogs) produces - the same sector and cluster sizes, the same 1 MiB
//! alignment - so the result looks like an image made the usual way.
//!
//! What it does not do: change an existing image, or write a fragmented
//! file. Everything is allocated front to back in one pass. The twin of
//! `backend/src/lib/exfatImage.js`.

pub const SECTOR: u64 = 512;
pub const MIB: u64 = 1024 * 1024;
/// The FAT and the cluster heap start on 1 MiB boundaries, as mkfs.exfat
/// puts them.
const BOUNDARY: u64 = MIB;
/// The end of a cluster chain in the FAT.
pub const EOC: u32 = 0xFFFF_FFFF;

/// One directory entry.
pub const ENTRY: usize = 32;
const TYPE_LABEL: u8 = 0x83;
const TYPE_BITMAP: u8 = 0x81;
const TYPE_UPCASE: u8 = 0x82;
const TYPE_FILE: u8 = 0x85;
const TYPE_STREAM: u8 = 0xC0;
const TYPE_NAME: u8 = 0xC1;
const ATTR_DIRECTORY: u16 = 0x10;
const ATTR_ARCHIVE: u16 = 0x20;
const FLAG_ALLOCATED: u8 = 0x01;
const FLAG_NO_FAT_CHAIN: u8 = 0x02;

/// The up-case table every exFAT volume carries, in its compressed on-disk
/// form: the "Recommended Up-case Table" of the specification, the one
/// mkfs.exfat and Windows write. Using the same bytes keeps images made here
/// indistinguishable from theirs.
pub const UPCASE_TABLE: &[u8] = include_bytes!("../data/exfat-upcase.bin");
pub const UPCASE_TABLE_CHECKSUM: u32 = 0xE619_D30D;

/// The cluster size for a volume, as mkfs.exfat picks it.
pub fn cluster_size_for(volume_bytes: u64) -> u64 {
    if volume_bytes <= 256 * MIB {
        4 * 1024
    } else if volume_bytes <= 32 * 1024 * MIB {
        32 * 1024
    } else {
        128 * 1024
    }
}

pub fn round_up(value: u64, to: u64) -> u64 {
    value.div_ceil(to) * to
}

/// The up-case table expanded to one entry per UTF-16 code unit. On disk it
/// is run-length compressed: `0xFFFF` followed by a count means "that many
/// characters map to themselves".
fn upcase() -> &'static [u16; 0x10000] {
    static TABLE: std::sync::OnceLock<Box<[u16; 0x10000]>> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let mut map = Box::new([0_u16; 0x10000]);
        for (at, slot) in map.iter_mut().enumerate() {
            *slot = at as u16;
        }
        let read = |at: usize| -> u16 { u16::from_le_bytes([UPCASE_TABLE[at], UPCASE_TABLE[at + 1]]) };
        let mut character = 0_usize;
        let mut at = 0_usize;
        while at + 1 < UPCASE_TABLE.len() && character < 0x10000 {
            let value = read(at);
            if value == 0xFFFF && at + 3 < UPCASE_TABLE.len() {
                character += read(at + 2) as usize;
                at += 2;
            } else {
                if let Some(slot) = map.get_mut(character) {
                    *slot = value;
                }
                character += 1;
            }
            at += 2;
        }
        map
    })
}

/// The rotate-and-add checksum of the format, 16 bits wide.
pub fn sum16(bytes: &[u8], skip: &dyn Fn(usize) -> bool) -> u16 {
    let mut sum: u32 = 0;
    for (at, byte) in bytes.iter().enumerate() {
        if skip(at) {
            continue;
        }
        sum = ((if sum & 1 != 0 { 0x8000 } else { 0 }) + (sum >> 1) + u32::from(*byte)) & 0xFFFF;
    }
    sum as u16
}

/// The same, 32 bits wide.
pub fn sum32(bytes: &[u8], skip: &dyn Fn(usize) -> bool) -> u32 {
    let mut sum: u32 = 0;
    for (at, byte) in bytes.iter().enumerate() {
        if skip(at) {
            continue;
        }
        sum = (if sum & 1 != 0 { 0x8000_0000_u32 } else { 0 })
            .wrapping_add(sum >> 1)
            .wrapping_add(u32::from(*byte));
    }
    sum
}

/// The hash a directory entry carries of its own name, up-cased.
pub fn name_hash(name: &str) -> u16 {
    let table = upcase();
    let mut bytes = Vec::with_capacity(name.len() * 2);
    for unit in name.encode_utf16() {
        let up = table.get(unit as usize).copied().unwrap_or(unit);
        bytes.extend_from_slice(&up.to_le_bytes());
    }
    sum16(&bytes, &|_| false)
}

/// A timestamp, DOS style. Written as UTC, which the offset byte says.
pub fn dos_time(unix_seconds: i64) -> u32 {
    let stamp = crate::bundle::iso8601_of_unix(unix_seconds);
    let number = |from: usize, to: usize| -> u32 {
        stamp
            .get(from..to)
            .and_then(|part| part.parse().ok())
            .unwrap_or(0)
    };
    let year = number(0, 4).clamp(1980, 2107);
    let (month, day) = (number(5, 7).max(1), number(8, 10).max(1));
    let (hour, minute, second) = (number(11, 13), number(14, 16), number(17, 19));
    ((year - 1980) << 25) | (month << 21) | (day << 16) | (hour << 11) | (minute << 5) | (second >> 1)
}

/// Whether a name can go in an exFAT directory.
pub fn check_name(name: &str, where_from: &str) -> Result<(), String> {
    let length = name.encode_utf16().count();
    if name.is_empty() || length > 255 {
        return Err(format!(
            "\"{where_from}\": exFAT names are 1 to 255 characters long"
        ));
    }
    if name
        .chars()
        .any(|c| "\"*/:<>?\\|".contains(c) || (c as u32) < 0x20)
    {
        return Err(format!(
            "\"{where_from}\": exFAT does not allow \" * / : < > ? \\ | in a name"
        ));
    }
    Ok(())
}

/// How many 32-byte entries a file or folder takes in its parent: the file
/// entry, the stream entry, and one name entry per 15 characters.
pub fn entries_for(name: &str) -> u64 {
    2 + (name.encode_utf16().count() as u64).div_ceil(15)
}

/// One file or folder going into the image.
#[derive(Debug, Clone)]
pub struct Node {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    /// When it was last changed, in seconds since the epoch.
    pub modified: i64,
    /// Where to read a file's bytes from.
    pub source: Option<std::path::PathBuf>,
    pub children: Vec<Node>,
    /// Filled in by `allocate`.
    pub first_cluster: u32,
    pub clusters: u64,
}

impl Node {
    pub fn dir(name: &str, modified: i64) -> Self {
        Self {
            name: name.to_string(),
            is_dir: true,
            size: 0,
            modified,
            source: None,
            children: Vec::new(),
            first_cluster: 0,
            clusters: 0,
        }
    }

    pub fn file(name: &str, size: u64, modified: i64, source: std::path::PathBuf) -> Self {
        Self {
            name: name.to_string(),
            is_dir: false,
            size,
            modified,
            source: Some(source),
            children: Vec::new(),
            first_cluster: 0,
            clusters: 0,
        }
    }

    /// Every node under this one, deepest last.
    pub fn walk<'a>(&'a self, out: &mut Vec<&'a Node>) {
        for child in &self.children {
            out.push(child);
            if child.is_dir {
                child.walk(out);
            }
        }
    }
}

/// How many clusters a tree needs at one cluster size.
pub fn clusters_needed(root: &Node, cluster_size: u64) -> u64 {
    fn count(dir: &Node, is_root: bool, cluster_size: u64, total: &mut u64) {
        let entries: u64 = u64::from(is_root) * 3
            + dir
                .children
                .iter()
                .map(|child| entries_for(&child.name))
                .sum::<u64>();
        *total += ((entries * ENTRY as u64).div_ceil(cluster_size)).max(1);
        for child in &dir.children {
            if child.is_dir {
                count(child, false, cluster_size, total);
            } else {
                *total += child.size.div_ceil(cluster_size);
            }
        }
    }
    let mut total = 0;
    count(root, true, cluster_size, &mut total);
    total
}

/// Gives every node its clusters, front to back. Answers the first free
/// cluster afterwards.
pub fn allocate(root: &mut Node, cluster_size: u64, first_free: u32) -> u32 {
    fn place(dir: &mut Node, is_root: bool, cluster_size: u64, next: &mut u32) {
        let entries: u64 = u64::from(is_root) * 3
            + dir
                .children
                .iter()
                .map(|child| entries_for(&child.name))
                .sum::<u64>();
        dir.clusters = ((entries * ENTRY as u64).div_ceil(cluster_size)).max(1);
        dir.first_cluster = *next;
        *next += dir.clusters as u32;
        for child in dir.children.iter_mut().filter(|child| !child.is_dir) {
            child.clusters = child.size.div_ceil(cluster_size);
            child.first_cluster = if child.clusters > 0 { *next } else { 0 };
            *next += child.clusters as u32;
        }
        for child in dir.children.iter_mut().filter(|child| child.is_dir) {
            place(child, false, cluster_size, next);
        }
    }
    let mut next = first_free;
    place(root, true, cluster_size, &mut next);
    next
}

/// Where the FAT and the cluster heap sit in a volume of this size.
#[derive(Debug, PartialEq, Eq)]
pub struct Geometry {
    pub fat_offset: u64,
    pub fat_bytes: u64,
    pub heap_offset: u64,
    pub cluster_count: u32,
}

pub fn geometry(volume_bytes: u64, cluster_size: u64) -> Geometry {
    let fat_offset = BOUNDARY;
    let fat_bytes = round_up(
        ((volume_bytes.saturating_sub(fat_offset)) / cluster_size) * 4,
        cluster_size,
    );
    let heap_offset = round_up(fat_offset + fat_bytes, BOUNDARY);
    let cluster_count = ((volume_bytes.saturating_sub(heap_offset)) / cluster_size) as u32;
    Geometry {
        fat_offset,
        fat_bytes,
        heap_offset,
        cluster_count,
    }
}

/// The twelve sectors a volume starts with, and the copy of them that
/// follows.
pub fn boot_region(
    volume_bytes: u64,
    cluster_size: u64,
    geometry: &Geometry,
    root_cluster: u32,
    percent_in_use: u8,
    serial: u32,
) -> Vec<u8> {
    let mut region = vec![0_u8; 12 * SECTOR as usize];
    {
        let b = &mut region[..SECTOR as usize];
        b[..3].copy_from_slice(&[0xEB, 0x76, 0x90]);
        b[3..11].copy_from_slice(b"EXFAT   ");
        // PartitionOffset stays zero: the image is the whole volume.
        b[72..80].copy_from_slice(&(volume_bytes / SECTOR).to_le_bytes());
        b[80..84].copy_from_slice(&((geometry.fat_offset / SECTOR) as u32).to_le_bytes());
        b[84..88].copy_from_slice(&((geometry.fat_bytes / SECTOR) as u32).to_le_bytes());
        b[88..92].copy_from_slice(&((geometry.heap_offset / SECTOR) as u32).to_le_bytes());
        b[92..96].copy_from_slice(&geometry.cluster_count.to_le_bytes());
        b[96..100].copy_from_slice(&root_cluster.to_le_bytes());
        b[100..104].copy_from_slice(&serial.to_le_bytes());
        // FileSystemRevision 1.00, then VolumeFlags (zero).
        b[104..106].copy_from_slice(&0x0100_u16.to_le_bytes());
        b[108] = SECTOR.trailing_zeros() as u8;
        b[109] = (cluster_size / SECTOR).trailing_zeros() as u8;
        b[110] = 1; // NumberOfFats
        b[111] = 0x80; // DriveSelect
        b[112] = percent_in_use;
        b[510..512].copy_from_slice(&0xAA55_u16.to_le_bytes());
    }
    // Sectors 1-8 are extended boot sectors: empty, but signed. 9 and 10
    // stay zero.
    for sector in 1..=8_u64 {
        let at = (sector * SECTOR + SECTOR - 4) as usize;
        region[at..at + 4].copy_from_slice(&0xAA55_0000_u32.to_le_bytes());
    }
    // Sector 11 is the checksum of sectors 0-10, repeated. VolumeFlags and
    // PercentInUse are left out of it, because they change while mounted.
    let checksum = sum32(&region[..11 * SECTOR as usize], &|at| {
        at == 106 || at == 107 || at == 112
    });
    let mut at = 11 * SECTOR as usize;
    while at < 12 * SECTOR as usize {
        region[at..at + 4].copy_from_slice(&checksum.to_le_bytes());
        at += 4;
    }
    region
}

/// The entries one child takes in its parent directory.
pub fn child_entries(node: &Node, cluster_size: u64) -> Vec<u8> {
    let name: Vec<u16> = node.name.encode_utf16().collect();
    let name_entries = name.len().div_ceil(15);
    let mut set = vec![0_u8; (2 + name_entries) * ENTRY];
    let stamp = dos_time(node.modified);

    set[0] = TYPE_FILE;
    set[1] = (1 + name_entries) as u8; // SecondaryCount
    let attributes = if node.is_dir { ATTR_DIRECTORY } else { ATTR_ARCHIVE };
    set[4..6].copy_from_slice(&attributes.to_le_bytes());
    for at in [8_usize, 12, 16] {
        set[at..at + 4].copy_from_slice(&stamp.to_le_bytes());
    }
    // The times above are UTC, which these three bytes say.
    set[22] = 0x80;
    set[23] = 0x80;
    set[24] = 0x80;

    let length = if node.is_dir {
        node.clusters * cluster_size
    } else {
        node.size
    };
    {
        let s = &mut set[ENTRY..2 * ENTRY];
        s[0] = TYPE_STREAM;
        // Everything is written in one piece, so "no FAT chain" is true; the
        // FAT is filled in as well, which keeps tools happy that ignore it.
        s[1] = if length > 0 {
            FLAG_ALLOCATED | FLAG_NO_FAT_CHAIN
        } else {
            FLAG_ALLOCATED
        };
        s[3] = name.len() as u8;
        s[4..6].copy_from_slice(&name_hash(&node.name).to_le_bytes());
        s[8..16].copy_from_slice(&length.to_le_bytes()); // ValidDataLength
        s[20..24].copy_from_slice(&node.first_cluster.to_le_bytes());
        s[24..32].copy_from_slice(&length.to_le_bytes()); // DataLength
    }
    for (index, part) in name.chunks(15).enumerate() {
        let entry = &mut set[(2 + index) * ENTRY..(3 + index) * ENTRY];
        entry[0] = TYPE_NAME;
        for (at, unit) in part.iter().enumerate() {
            entry[2 + at * 2..4 + at * 2].copy_from_slice(&unit.to_le_bytes());
        }
    }
    let checksum = sum16(&set, &|at| at == 2 || at == 3);
    set[2..4].copy_from_slice(&checksum.to_le_bytes());
    set
}

/// The three entries the root carries before anything else: the volume
/// label, the allocation bitmap and the up-case table.
pub fn root_head(label: &str, bitmap_cluster: u32, bitmap_bytes: u64, upcase_cluster: u32) -> Vec<u8> {
    let mut head = vec![0_u8; 3 * ENTRY];
    let label: Vec<u16> = label.encode_utf16().take(11).collect();
    head[0] = TYPE_LABEL;
    head[1] = label.len() as u8;
    for (at, unit) in label.iter().enumerate() {
        head[2 + at * 2..4 + at * 2].copy_from_slice(&unit.to_le_bytes());
    }
    {
        let bitmap = &mut head[ENTRY..2 * ENTRY];
        bitmap[0] = TYPE_BITMAP;
        bitmap[20..24].copy_from_slice(&bitmap_cluster.to_le_bytes());
        bitmap[24..32].copy_from_slice(&bitmap_bytes.to_le_bytes());
    }
    {
        let up = &mut head[2 * ENTRY..3 * ENTRY];
        up[0] = TYPE_UPCASE;
        up[4..8].copy_from_slice(&UPCASE_TABLE_CHECKSUM.to_le_bytes());
        up[20..24].copy_from_slice(&upcase_cluster.to_le_bytes());
        up[24..32].copy_from_slice(&(UPCASE_TABLE.len() as u64).to_le_bytes());
    }
    head
}

/// One directory's own cluster data: the entries of everything in it.
pub fn directory_data(dir: &Node, cluster_size: u64, root_extras: Option<&[u8]>) -> Vec<u8> {
    let mut data = vec![0_u8; (dir.clusters * cluster_size) as usize];
    let mut at = 0;
    if let Some(extras) = root_extras {
        data[..extras.len()].copy_from_slice(extras);
        at = extras.len();
    }
    for child in &dir.children {
        let set = child_entries(child, cluster_size);
        data[at..at + set.len()].copy_from_slice(&set);
        at += set.len();
    }
    data
}

/// The size an image has to be for a tree, and everything that follows from
/// it. Starts from the size the caller wanted and grows until the content
/// fits, because the cluster size depends on the volume size and the content
/// depends on the cluster size.
#[derive(Debug)]
pub struct Layout {
    pub volume_bytes: u64,
    pub cluster_size: u64,
    pub geometry: Geometry,
    pub bitmap_cluster: u32,
    pub bitmap_bytes: u64,
    pub bitmap_clusters: u64,
    pub upcase_cluster: u32,
    pub upcase_clusters: u64,
    /// The first cluster nothing is in.
    pub first_free: u32,
}

pub fn plan(root: &mut Node, wanted_bytes: u64) -> Result<Layout, String> {
    let mut volume_bytes = round_up(wanted_bytes, MIB).max(8 * MIB);
    loop {
        let cluster_size = cluster_size_for(volume_bytes);
        let geometry = geometry(volume_bytes, cluster_size);
        let bitmap_bytes = u64::from(geometry.cluster_count).div_ceil(8);
        let bitmap_clusters = bitmap_bytes.div_ceil(cluster_size);
        let upcase_clusters = (UPCASE_TABLE.len() as u64).div_ceil(cluster_size);
        let need = bitmap_clusters + upcase_clusters + clusters_needed(root, cluster_size);
        if need <= u64::from(geometry.cluster_count) {
            if geometry.cluster_count > 0xFFFF_FFF5 {
                return Err("the image would be larger than exFAT allows".into());
            }
            let bitmap_cluster = 2;
            let upcase_cluster = bitmap_cluster + bitmap_clusters as u32;
            let first_free = allocate(root, cluster_size, upcase_cluster + upcase_clusters as u32);
            return Ok(Layout {
                volume_bytes,
                cluster_size,
                geometry,
                bitmap_cluster,
                bitmap_bytes,
                bitmap_clusters,
                upcase_cluster,
                upcase_clusters,
                first_free,
            });
        }
        volume_bytes = round_up(geometry.heap_offset + (need + 1) * cluster_size, MIB);
    }
}

impl Layout {
    /// Where one cluster's bytes are in the image.
    pub fn offset_of(&self, cluster: u32) -> u64 {
        self.geometry.heap_offset + u64::from(cluster - 2) * self.cluster_size
    }

    /// How much of the volume is in use, as the boot sector records it.
    pub fn percent_in_use(&self) -> u8 {
        let used = u64::from(self.first_free - 2);
        if self.geometry.cluster_count == 0 {
            return 0;
        }
        (used * 100 / u64::from(self.geometry.cluster_count)).min(100) as u8
    }

    /// The FAT: entry 0 is the media type, entry 1 is reserved, then one
    /// chain per allocation. Only the used part is written; the rest stays
    /// zero.
    pub fn fat(&self, root: &Node) -> Vec<u8> {
        fn chain(fat: &mut [u8], first: u32, count: u64) {
            for at in 0..count {
                let value = if at == count - 1 {
                    EOC
                } else {
                    first + at as u32 + 1
                };
                let byte = (first as usize + at as usize) * 4;
                if byte + 4 <= fat.len() {
                    fat[byte..byte + 4].copy_from_slice(&value.to_le_bytes());
                }
            }
        }
        let mut fat = vec![0_u8; self.first_free as usize * 4];
        fat[0..4].copy_from_slice(&0xFFFF_FFF8_u32.to_le_bytes());
        fat[4..8].copy_from_slice(&EOC.to_le_bytes());
        chain(&mut fat, self.bitmap_cluster, self.bitmap_clusters);
        chain(&mut fat, self.upcase_cluster, self.upcase_clusters);
        chain(&mut fat, root.first_cluster, root.clusters);
        let mut all = Vec::new();
        root.walk(&mut all);
        for node in all {
            if node.clusters > 0 {
                chain(&mut fat, node.first_cluster, node.clusters);
            }
        }
        fat
    }

    /// The allocation bitmap. Clusters are handed out front to back, so the
    /// used ones are simply the first so many bits.
    pub fn bitmap(&self) -> Vec<u8> {
        let used = (self.first_free - 2) as usize;
        let mut bitmap = vec![0_u8; used.div_ceil(8)];
        let whole = used / 8;
        for byte in bitmap.iter_mut().take(whole) {
            *byte = 0xFF;
        }
        if !used.is_multiple_of(8) {
            if let Some(last) = bitmap.last_mut() {
                *last = (1_u8 << (used % 8)) - 1;
            }
        }
        bitmap
    }
}

// ── Reading ───────────────────────────────────────────────────────────────

/// What a volume's first sector says about it.
#[derive(Debug, PartialEq, Eq)]
pub struct Volume {
    pub cluster_size: u64,
    pub fat_offset: u64,
    pub heap_offset: u64,
    pub cluster_count: u32,
    pub root_cluster: u32,
}

impl Volume {
    /// Where one cluster's bytes are.
    pub fn offset_of(&self, cluster: u32) -> u64 {
        self.heap_offset + u64::from(cluster - 2) * self.cluster_size
    }

    /// Whether a cluster number is one this volume has.
    pub fn holds(&self, cluster: u32) -> bool {
        cluster >= 2 && cluster < self.cluster_count + 2
    }
}

/// Reads the boot sector. Anything that is not one is refused rather than
/// read as nonsense.
pub fn read_boot(sector: &[u8]) -> Result<Volume, String> {
    if sector.len() < SECTOR as usize {
        return Err("not an exFAT image".into());
    }
    let signature = u16::from_le_bytes([sector[510], sector[511]]);
    if &sector[3..11] != b"EXFAT   " || signature != 0xAA55 {
        return Err("not an exFAT image".into());
    }
    let u32_at = |at: usize| u32::from_le_bytes([sector[at], sector[at + 1], sector[at + 2], sector[at + 3]]);
    // The two shifts the format records its sizes as.
    if sector[108] > 12 || sector[109] > 25 {
        return Err("not an exFAT image".into());
    }
    let sector_size = 1_u64 << sector[108];
    let cluster_size = sector_size << sector[109];
    Ok(Volume {
        cluster_size,
        fat_offset: u64::from(u32_at(80)) * sector_size,
        heap_offset: u64::from(u32_at(88)) * sector_size,
        cluster_count: u32_at(92),
        root_cluster: u32_at(96),
    })
}

/// One thing a directory holds.
#[derive(Debug, PartialEq, Eq)]
pub struct Found {
    pub name: String,
    pub is_dir: bool,
    /// When it was last changed, in seconds since the epoch.
    pub modified: i64,
    /// Whether its clusters run one after another, which is what the "no FAT
    /// chain" flag says.
    pub contiguous: bool,
    pub first_cluster: u32,
    /// What the file holds.
    pub size: u64,
    /// What was set aside for it, which is what a directory's own length is.
    pub allocated: u64,
}

/// A directory's label, if it is the root, and everything in it.
pub fn read_directory(data: &[u8]) -> (String, Vec<Found>) {
    let mut label = String::new();
    let mut found = Vec::new();
    let mut at = 0;
    while at + ENTRY <= data.len() {
        let kind = data[at];
        if kind == 0 {
            // The end of the directory.
            break;
        }
        if kind == TYPE_LABEL {
            let length = (data[at + 1] as usize).min(11);
            label = utf16_at(&data[at + 2..], length);
        } else if kind == TYPE_FILE {
            let secondary = data[at + 1] as usize;
            if at + (1 + secondary) * ENTRY > data.len() || secondary == 0 {
                break;
            }
            let stream = &data[at + ENTRY..at + 2 * ENTRY];
            if stream[0] != TYPE_STREAM {
                at += ENTRY;
                continue;
            }
            let mut name = String::new();
            for entry in 2..=secondary {
                let part = &data[at + entry * ENTRY..at + (entry + 1) * ENTRY];
                if part[0] == TYPE_NAME {
                    name.push_str(&utf16_at(&part[2..], 15));
                }
            }
            let units = stream[3] as usize;
            // The name's length is in UTF-16 code units, not characters.
            let name: String = {
                let kept: Vec<u16> = name.encode_utf16().take(units).collect();
                String::from_utf16_lossy(&kept)
            };
            let attributes = u16::from_le_bytes([data[at + 4], data[at + 5]]);
            found.push(Found {
                name,
                is_dir: attributes & ATTR_DIRECTORY != 0,
                modified: from_dos_time(u32::from_le_bytes([
                    data[at + 12],
                    data[at + 13],
                    data[at + 14],
                    data[at + 15],
                ])),
                contiguous: stream[1] & FLAG_NO_FAT_CHAIN != 0,
                first_cluster: u32::from_le_bytes(stream[20..24].try_into().unwrap_or([0; 4])),
                size: u64::from_le_bytes(stream[8..16].try_into().unwrap_or([0; 8])),
                allocated: u64::from_le_bytes(stream[24..32].try_into().unwrap_or([0; 8])),
            });
            at += secondary * ENTRY;
        }
        at += ENTRY;
    }
    (label, found)
}

fn utf16_at(bytes: &[u8], units: usize) -> String {
    let mut out = Vec::with_capacity(units);
    for unit in 0..units {
        let at = unit * 2;
        if at + 1 >= bytes.len() {
            break;
        }
        let value = u16::from_le_bytes([bytes[at], bytes[at + 1]]);
        if value == 0 {
            break;
        }
        out.push(value);
    }
    String::from_utf16_lossy(&out)
}

/// A DOS timestamp back to seconds since the epoch.
pub fn from_dos_time(value: u32) -> i64 {
    let (year, month, day) = (
        1980 + (value >> 25) as i64,
        ((value >> 21) & 0xF) as i64,
        ((value >> 16) & 0x1F) as i64,
    );
    let (hour, minute, second) = (
        ((value >> 11) & 0x1F) as i64,
        ((value >> 5) & 0x3F) as i64,
        ((value & 0x1F) * 2) as i64,
    );
    if month == 0 || day == 0 {
        return 0;
    }
    // Days since the epoch, by the civil-calendar formula.
    let (y, m) = if month <= 2 {
        (year - 1, month + 12)
    } else {
        (year, month)
    };
    let era = y.div_euclid(400);
    let year_of_era = y - era * 400;
    let day_of_year = (153 * (m - 3) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    days * 86_400 + hour * 3_600 + minute * 60 + second
}

/// A name out of an image never gets to leave the folder it is extracted
/// into.
pub fn is_safe_extract_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains('\0')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> Node {
        let mut root = Node::dir("", 1_700_000_000);
        root.children.push(Node::file(
            "eboot.bin",
            5_000_000,
            1_700_000_000,
            "/tmp/eboot.bin".into(),
        ));
        let mut meta = Node::dir("sce_sys", 1_700_000_000);
        meta.children.push(Node::file(
            "param.json",
            64,
            1_700_000_000,
            "/tmp/param.json".into(),
        ));
        root.children.push(meta);
        root
    }

    #[test]
    fn the_up_case_table_is_the_one_the_specification_recommends() {
        assert_eq!(UPCASE_TABLE.len(), 5836);
        // The checksum the volume records, over the bytes themselves.
        assert_eq!(sum32(UPCASE_TABLE, &|_| false), UPCASE_TABLE_CHECKSUM);
        // Expanded, it up-cases what it should and leaves the rest alone.
        let table = upcase();
        assert_eq!(table['a' as usize], 'A' as u16);
        assert_eq!(table['z' as usize], 'Z' as u16);
        assert_eq!(table['A' as usize], 'A' as u16);
        assert_eq!(table['1' as usize], '1' as u16);
        assert_eq!(table['á' as usize], 'Á' as u16);
    }

    #[test]
    fn a_cluster_size_follows_the_volume_the_way_mkfs_picks_it() {
        assert_eq!(cluster_size_for(100 * MIB), 4 * 1024);
        assert_eq!(cluster_size_for(256 * MIB), 4 * 1024);
        assert_eq!(cluster_size_for(257 * MIB), 32 * 1024);
        assert_eq!(cluster_size_for(32 * 1024 * MIB), 32 * 1024);
        assert_eq!(cluster_size_for(64 * 1024 * MIB), 128 * 1024);
    }

    #[test]
    fn a_name_that_exfat_cannot_hold_is_refused() {
        assert!(check_name("eboot.bin", "/tmp/eboot.bin").is_ok());
        assert!(check_name("Žlutý kůň.txt", "x").is_ok());
        assert!(check_name("", "x").is_err());
        assert!(check_name(&"a".repeat(256), "x").is_err());
        for bad in ["a/b", "a:b", "a?b", "a*b", "a<b", "a>b", "a|b", "a\"b", "a\\b"] {
            assert!(check_name(bad, "x").is_err(), "{bad}");
        }
        assert!(check_name("a\u{1}b", "x").is_err());
    }

    #[test]
    fn a_name_takes_one_entry_per_fifteen_characters() {
        assert_eq!(entries_for("a"), 3);
        assert_eq!(entries_for(&"a".repeat(15)), 3);
        assert_eq!(entries_for(&"a".repeat(16)), 4);
        assert_eq!(entries_for(&"a".repeat(255)), 2 + 17);
    }

    #[test]
    fn every_cluster_is_handed_out_once_front_to_back() {
        let mut root = tree();
        let cluster_size = 4 * 1024;
        let needed = clusters_needed(&root, cluster_size);
        let first_free = allocate(&mut root, cluster_size, 10);

        // The root, its two children's data, and the subfolder.
        assert_eq!(root.first_cluster, 10);
        assert_eq!(root.clusters, 1);
        let file = &root.children[0];
        assert_eq!(file.first_cluster, 11);
        assert_eq!(file.clusters, 5_000_000_u64.div_ceil(cluster_size));
        let meta = &root.children[1];
        // The subfolder comes after the root's own files.
        assert_eq!(meta.first_cluster, 11 + file.clusters as u32);
        assert_eq!(meta.clusters, 1);
        assert_eq!(meta.children[0].first_cluster, meta.first_cluster + 1);
        // Nothing overlaps and nothing is skipped.
        assert_eq!(u64::from(first_free - 10), needed);
    }

    #[test]
    fn a_volume_grows_until_the_content_fits() {
        let mut root = tree();
        // Far too small for a 5 MB file: it is grown, not refused.
        let layout = plan(&mut root, MIB).expect("a layout");
        assert!(layout.volume_bytes >= 8 * MIB);
        assert!(layout.volume_bytes.is_multiple_of(MIB));
        let needed = clusters_needed(&root, layout.cluster_size);
        assert!(
            u64::from(layout.geometry.cluster_count)
                >= needed + layout.bitmap_clusters + layout.upcase_clusters
        );
        // The bitmap, then the up-case table, then the content.
        assert_eq!(layout.bitmap_cluster, 2);
        assert_eq!(layout.upcase_cluster, 2 + layout.bitmap_clusters as u32);
        assert_eq!(
            root.first_cluster,
            layout.upcase_cluster + layout.upcase_clusters as u32
        );
        assert!(layout.percent_in_use() <= 100);

        // A size the caller asked for and the content fits in is kept.
        let mut small = Node::dir("", 0);
        small.children.push(Node::file("a.bin", 1024, 0, "/tmp/a".into()));
        let roomy = plan(&mut small, 64 * MIB).expect("a layout");
        assert_eq!(roomy.volume_bytes, 64 * MIB);
    }

    #[test]
    fn the_boot_region_says_where_everything_is() {
        let mut root = tree();
        let layout = plan(&mut root, 64 * MIB).expect("a layout");
        let region = boot_region(
            layout.volume_bytes,
            layout.cluster_size,
            &layout.geometry,
            root.first_cluster,
            layout.percent_in_use(),
            0x1234_5678,
        );
        assert_eq!(region.len(), 12 * SECTOR as usize);
        assert_eq!(&region[3..11], b"EXFAT   ");
        let u32_at = |at: usize| u32::from_le_bytes(region[at..at + 4].try_into().unwrap());
        let u64_at = |at: usize| u64::from_le_bytes(region[at..at + 8].try_into().unwrap());
        assert_eq!(u64_at(72), layout.volume_bytes / SECTOR);
        assert_eq!(u32_at(80), (layout.geometry.fat_offset / SECTOR) as u32);
        assert_eq!(u32_at(88), (layout.geometry.heap_offset / SECTOR) as u32);
        assert_eq!(u32_at(92), layout.geometry.cluster_count);
        assert_eq!(u32_at(96), root.first_cluster);
        assert_eq!(region[108], 9); // 512-byte sectors
        assert_eq!(region[110], 1); // one FAT
        assert_eq!(&region[510..512], &0xAA55_u16.to_le_bytes());
        // Every extended boot sector is signed.
        for sector in 1..=8_usize {
            let at = sector * SECTOR as usize + SECTOR as usize - 4;
            assert_eq!(u32_at(at), 0xAA55_0000);
        }
        // And sector 11 is the checksum of the ones before it, repeated.
        let checksum = sum32(&region[..11 * SECTOR as usize], &|at| {
            at == 106 || at == 107 || at == 112
        });
        assert_eq!(u32_at(11 * SECTOR as usize), checksum);
        assert_eq!(u32_at(12 * SECTOR as usize - 4), checksum);
    }

    #[test]
    fn a_childs_entries_describe_it_the_way_a_reader_expects() {
        let mut root = tree();
        let layout = plan(&mut root, 64 * MIB).expect("a layout");
        let file = &root.children[0];
        let set = child_entries(file, layout.cluster_size);
        // A nine-character name: file entry, stream entry, one name entry.
        assert_eq!(set.len(), 3 * ENTRY);
        assert_eq!(set[0], 0x85);
        assert_eq!(set[1], 2); // SecondaryCount
        assert_eq!(u16::from_le_bytes(set[4..6].try_into().unwrap()), ATTR_ARCHIVE);
        let stream = &set[ENTRY..2 * ENTRY];
        assert_eq!(stream[0], 0xC0);
        assert_eq!(stream[1], FLAG_ALLOCATED | FLAG_NO_FAT_CHAIN);
        assert_eq!(stream[3], 9); // the name's length
        assert_eq!(u64::from_le_bytes(stream[24..32].try_into().unwrap()), file.size);
        assert_eq!(
            u32::from_le_bytes(stream[20..24].try_into().unwrap()),
            file.first_cluster
        );
        let name = &set[2 * ENTRY..3 * ENTRY];
        assert_eq!(name[0], 0xC1);
        assert_eq!(
            String::from_utf16_lossy(
                &(0..9)
                    .map(|at| u16::from_le_bytes(name[2 + at * 2..4 + at * 2].try_into().unwrap()))
                    .collect::<Vec<u16>>()
            ),
            "eboot.bin"
        );
        // The set carries its own checksum, over everything but itself.
        let recorded = u16::from_le_bytes(set[2..4].try_into().unwrap());
        assert_eq!(recorded, sum16(&set, &|at| at == 2 || at == 3));

        // A folder says so, and its length is its clusters.
        let meta = child_entries(&root.children[1], layout.cluster_size);
        assert_eq!(u16::from_le_bytes(meta[4..6].try_into().unwrap()), ATTR_DIRECTORY);
        assert_eq!(
            u64::from_le_bytes(meta[ENTRY + 24..ENTRY + 32].try_into().unwrap()),
            root.children[1].clusters * layout.cluster_size
        );
    }

    #[test]
    fn a_long_name_runs_over_several_entries() {
        let mut node = Node::file(&"a".repeat(40), 1, 0, "/tmp/a".into());
        node.first_cluster = 10;
        node.clusters = 1;
        let set = child_entries(&node, 4096);
        // 40 characters: three name entries.
        assert_eq!(set.len(), 5 * ENTRY);
        assert_eq!(set[1], 4);
        assert_eq!(set[ENTRY + 3], 40);
        for at in 2..5 {
            assert_eq!(set[at * ENTRY], 0xC1);
        }
    }

    #[test]
    fn the_root_carries_the_label_the_bitmap_and_the_up_case_table() {
        let head = root_head("PS5DATA", 2, 1024, 3);
        assert_eq!(head.len(), 3 * ENTRY);
        assert_eq!(head[0], 0x83);
        assert_eq!(head[1], 7);
        assert_eq!(head[ENTRY], 0x81);
        assert_eq!(
            u32::from_le_bytes(head[ENTRY + 20..ENTRY + 24].try_into().unwrap()),
            2
        );
        assert_eq!(
            u64::from_le_bytes(head[ENTRY + 24..ENTRY + 32].try_into().unwrap()),
            1024
        );
        assert_eq!(head[2 * ENTRY], 0x82);
        assert_eq!(
            u32::from_le_bytes(head[2 * ENTRY + 4..2 * ENTRY + 8].try_into().unwrap()),
            UPCASE_TABLE_CHECKSUM
        );
        assert_eq!(
            u64::from_le_bytes(head[2 * ENTRY + 24..2 * ENTRY + 32].try_into().unwrap()),
            UPCASE_TABLE.len() as u64
        );
        // A label longer than the format allows is cut, not refused.
        let long = root_head("a very long volume label", 2, 8, 3);
        assert_eq!(long[1], 11);
    }

    #[test]
    fn the_fat_and_the_bitmap_agree_with_what_was_allocated() {
        let mut root = tree();
        let layout = plan(&mut root, 64 * MIB).expect("a layout");
        let fat = layout.fat(&root);
        let entry = |cluster: u32| {
            u32::from_le_bytes(
                fat[cluster as usize * 4..cluster as usize * 4 + 4]
                    .try_into()
                    .unwrap(),
            )
        };
        assert_eq!(entry(0), 0xFFFF_FFF8);
        assert_eq!(entry(1), EOC);
        // The root is one cluster, so its chain ends at once.
        assert_eq!(entry(root.first_cluster), EOC);
        // The file is several, so its chain runs and then ends.
        let file = &root.children[0];
        assert_eq!(entry(file.first_cluster), file.first_cluster + 1);
        assert_eq!(entry(file.first_cluster + file.clusters as u32 - 1), EOC);

        // Every cluster in use is marked, and nothing past them is.
        let bitmap = layout.bitmap();
        let used = (layout.first_free - 2) as usize;
        assert_eq!(bitmap.len(), used.div_ceil(8));
        let bit = |at: usize| bitmap[at / 8] >> (at % 8) & 1;
        assert_eq!(bit(0), 1);
        assert_eq!(bit(used - 1), 1);
        if !used.is_multiple_of(8) {
            assert_eq!(bit(used), 0);
        }
    }

    #[test]
    fn a_directorys_data_holds_its_children_in_order() {
        let mut root = tree();
        let layout = plan(&mut root, 64 * MIB).expect("a layout");
        let head = root_head("PS5DATA", 2, layout.bitmap_bytes, layout.upcase_cluster);
        let data = directory_data(&root, layout.cluster_size, Some(&head));
        assert_eq!(data.len() as u64, root.clusters * layout.cluster_size);
        // The label, bitmap and up-case entries first, then the children.
        assert_eq!(data[0], 0x83);
        assert_eq!(data[ENTRY], 0x81);
        assert_eq!(data[2 * ENTRY], 0x82);
        assert_eq!(data[3 * ENTRY], 0x85);
        // And the folder after the file, as they were listed.
        let after_file = 3 * ENTRY + child_entries(&root.children[0], layout.cluster_size).len();
        assert_eq!(data[after_file], 0x85);
        assert_eq!(
            u16::from_le_bytes(data[after_file + 4..after_file + 6].try_into().unwrap()),
            ATTR_DIRECTORY
        );
    }

    #[test]
    fn a_boot_sector_is_read_back_or_refused() {
        let mut root = tree();
        let layout = plan(&mut root, 64 * MIB).expect("a layout");
        let region = boot_region(
            layout.volume_bytes,
            layout.cluster_size,
            &layout.geometry,
            root.first_cluster,
            layout.percent_in_use(),
            1,
        );
        let volume = read_boot(&region).expect("a volume");
        assert_eq!(volume.cluster_size, layout.cluster_size);
        assert_eq!(volume.fat_offset, layout.geometry.fat_offset);
        assert_eq!(volume.heap_offset, layout.geometry.heap_offset);
        assert_eq!(volume.cluster_count, layout.geometry.cluster_count);
        assert_eq!(volume.root_cluster, root.first_cluster);
        // The same arithmetic the writer used.
        assert_eq!(
            volume.offset_of(root.first_cluster),
            layout.offset_of(root.first_cluster)
        );
        assert!(volume.holds(2));
        assert!(!volume.holds(1));
        assert!(!volume.holds(volume.cluster_count + 2));

        // Anything that is not one says so rather than being read.
        assert!(read_boot(b"too short").is_err());
        assert!(read_boot(&vec![0_u8; SECTOR as usize]).is_err());
        let mut no_signature = region.clone();
        no_signature[510] = 0;
        assert!(read_boot(&no_signature).is_err());
        let mut silly_shift = region.clone();
        silly_shift[109] = 99;
        assert!(read_boot(&silly_shift).is_err());
    }

    #[test]
    fn a_directory_is_read_back_as_what_was_written_into_it() {
        let mut root = tree();
        let layout = plan(&mut root, 64 * MIB).expect("a layout");
        let head = root_head("PS5DATA", 2, layout.bitmap_bytes, layout.upcase_cluster);
        let data = directory_data(&root, layout.cluster_size, Some(&head));

        let (label, found) = read_directory(&data);
        assert_eq!(label, "PS5DATA");
        assert_eq!(found.len(), 2);

        let file = &found[0];
        assert_eq!(file.name, "eboot.bin");
        assert!(!file.is_dir);
        assert_eq!(file.size, 5_000_000);
        assert_eq!(file.first_cluster, root.children[0].first_cluster);
        assert!(file.contiguous);
        assert_eq!(file.modified, 1_700_000_000);

        let folder = &found[1];
        assert_eq!(folder.name, "sce_sys");
        assert!(folder.is_dir);
        assert_eq!(folder.allocated, root.children[1].clusters * layout.cluster_size);

        // A directory with nothing in it reads as nothing, not as an error.
        assert_eq!(read_directory(&[0_u8; 64]).1.len(), 0);
        assert_eq!(read_directory(&[]).1.len(), 0);
    }

    #[test]
    fn a_long_name_is_read_back_whole() {
        let name = "a name long enough to need three entries of its own.bin";
        let mut root = Node::dir("", 0);
        root.children.push(Node::file(name, 10, 0, "/tmp/x".into()));
        let layout = plan(&mut root, 64 * MIB).expect("a layout");
        let data = directory_data(&root, layout.cluster_size, None);
        let (_, found) = read_directory(&data);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, name);
    }

    #[test]
    fn a_name_out_of_an_image_cannot_leave_the_folder() {
        assert!(is_safe_extract_name("eboot.bin"));
        assert!(!is_safe_extract_name(""));
        assert!(!is_safe_extract_name("."));
        assert!(!is_safe_extract_name(".."));
        assert!(!is_safe_extract_name("a/b"));
        assert!(!is_safe_extract_name("a\\b"));
    }

    #[test]
    fn a_timestamp_survives_the_trip_through_the_format() {
        for moment in [0_i64, 1_700_000_000, 2_000_000_000] {
            let written = dos_time(moment);
            let read = from_dos_time(written);
            // Two-second resolution is all the format has.
            assert!((read - moment.max(315_532_800)).abs() <= 2, "{moment} -> {read}");
        }
        // Nonsense reads as nothing rather than a date in antiquity.
        assert_eq!(from_dos_time(0), 0);
    }

    #[test]
    fn a_timestamp_is_stored_the_way_dos_stored_them() {
        // 2023-11-14T22:13:20Z
        let stamp = dos_time(1_700_000_000);
        assert_eq!(1980 + (stamp >> 25), 2023);
        assert_eq!((stamp >> 21) & 0xF, 11);
        assert_eq!((stamp >> 16) & 0x1F, 14);
        assert_eq!((stamp >> 11) & 0x1F, 22);
        assert_eq!((stamp >> 5) & 0x3F, 13);
        assert_eq!((stamp & 0x1F) * 2, 20);
        // Anything before the format's own epoch is clamped into it.
        assert_eq!(1980 + (dos_time(0) >> 25), 1980);
    }
}
