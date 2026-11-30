//! Writing an exFAT image. The layout and every structure in it are in
//! `p5_domain::exfat`; this reads the source folder and writes the file.
//!
//! ShadowMountPlus on a PS5 mounts a raw `.exfat` image straight off
//! external storage. The Node backend makes one by formatting a file,
//! attaching it as a loop device and mounting it, which needs `CAP_SYS_ADMIN`
//! on Linux and administrator rights on Windows. Nothing here needs either:
//! the image is laid out and written as a plain file.

use anyhow::Result;
use p5_domain::exfat as rules;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

/// How much is read at a time while a file's data is copied in.
const CHUNK: usize = 4 * 1024 * 1024;

/// What was written.
#[derive(Debug)]
pub struct Written {
    pub size_bytes: u64,
    pub cluster_size: u64,
    pub files: u64,
    pub folders: u64,
}

/// Reads a folder - or one file - into the tree the layout is made from.
pub fn scan(source: &Path) -> Result<rules::Node> {
    let meta = std::fs::metadata(source)?;
    let modified = modified_of(&meta);
    let mut root = rules::Node::dir("", modified);
    if !meta.is_dir() {
        let name = source
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default();
        rules::check_name(&name, &source.to_string_lossy()).map_err(anyhow::Error::msg)?;
        // A single file becomes the only entry of the image's root.
        root.children.push(rules::Node::file(
            &name,
            meta.len(),
            modified,
            source.to_path_buf(),
        ));
        return Ok(root);
    }
    walk(source, &mut root)?;
    Ok(root)
}

fn walk(dir: &Path, node: &mut rules::Node) -> Result<()> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)?.flatten().collect();
    // One order, so the same folder always makes the same image.
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let name = entry.file_name().to_string_lossy().to_string();
        // A link that leads nowhere, or a file that vanished, is skipped.
        let Ok(meta) = entry.metadata() else { continue };
        let full = entry.path();
        if meta.is_dir() {
            rules::check_name(&name, &full.to_string_lossy()).map_err(anyhow::Error::msg)?;
            let mut child = rules::Node::dir(&name, modified_of(&meta));
            walk(&full, &mut child)?;
            node.children.push(child);
        } else if meta.is_file() {
            rules::check_name(&name, &full.to_string_lossy()).map_err(anyhow::Error::msg)?;
            node.children
                .push(rules::Node::file(&name, meta.len(), modified_of(&meta), full));
        }
    }
    Ok(())
}

fn modified_of(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|since| since.as_secs() as i64)
        .unwrap_or(0)
}

/// Writes an image holding the contents of a folder, or one file.
///
/// `wanted_bytes` is the size asked for; it is grown when the content needs
/// more. `progress` is called with the file data written so far, and
/// `cancelled` is checked between chunks.
pub fn write(
    source: &Path,
    out: &Path,
    label: &str,
    wanted_bytes: u64,
    progress: &(dyn Fn(u64, u64) + Send + Sync),
    cancelled: &(dyn Fn() -> bool + Send + Sync),
) -> Result<Written> {
    let mut root = scan(source)?;
    let layout = rules::plan(&mut root, wanted_bytes).map_err(anyhow::Error::msg)?;

    let mut all = Vec::new();
    root.walk(&mut all);
    let folders = all.iter().filter(|node| node.is_dir).count() as u64;
    let files = all.iter().filter(|node| !node.is_dir).count() as u64;
    let total_data: u64 = all.iter().filter(|node| !node.is_dir).map(|node| node.size).sum();

    let _ = std::fs::remove_file(out);
    let mut image = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(out)?;
    // The size first. The file is sparse, so only what is written below
    // takes room on disk.
    image.set_len(layout.volume_bytes)?;

    let at = |image: &mut std::fs::File, offset: u64, bytes: &[u8]| -> Result<()> {
        image.seek(SeekFrom::Start(offset))?;
        image.write_all(bytes)?;
        Ok(())
    };

    let serial = u32::from_le_bytes(
        <sha2::Sha256 as sha2::Digest>::digest(
            format!("{}-{:?}", std::process::id(), std::time::SystemTime::now()).as_bytes(),
        )[..4]
            .try_into()
            .unwrap_or([0; 4]),
    );
    let boot = rules::boot_region(
        layout.volume_bytes,
        layout.cluster_size,
        &layout.geometry,
        root.first_cluster,
        layout.percent_in_use(),
        serial,
    );
    at(&mut image, 0, &boot)?;
    // The backup boot region, which a reader falls back to.
    at(&mut image, 12 * rules::SECTOR, &boot)?;

    at(&mut image, layout.geometry.fat_offset, &layout.fat(&root))?;
    at(
        &mut image,
        layout.offset_of(layout.bitmap_cluster),
        &layout.bitmap(),
    )?;
    at(
        &mut image,
        layout.offset_of(layout.upcase_cluster),
        rules::UPCASE_TABLE,
    )?;

    // The directories, the root first with its label, bitmap and up-case
    // entries in front of its children.
    let head = rules::root_head(
        label,
        layout.bitmap_cluster,
        layout.bitmap_bytes,
        layout.upcase_cluster,
    );
    write_dir(&mut image, &root, &layout, Some(&head))?;

    // The file data, one file after another.
    let mut done = 0_u64;
    let mut buffer = vec![0_u8; CHUNK];
    for node in all.iter().filter(|node| !node.is_dir && node.size > 0) {
        let Some(from) = node.source.as_ref() else {
            continue;
        };
        let mut input = std::fs::File::open(from)?;
        let mut offset = layout.offset_of(node.first_cluster);
        let mut left = node.size;
        while left > 0 {
            if cancelled() {
                return Err(anyhow::anyhow!("cancelled"));
            }
            let want = usize::try_from(left).unwrap_or(CHUNK).min(CHUNK);
            let read = input.read(&mut buffer[..want])?;
            if read == 0 {
                anyhow::bail!("{} got shorter while it was being copied", from.display());
            }
            at(&mut image, offset, &buffer[..read])?;
            offset += read as u64;
            left -= read as u64;
            done += read as u64;
            progress(done, total_data);
        }
    }
    image.sync_all()?;
    Ok(Written {
        size_bytes: layout.volume_bytes,
        cluster_size: layout.cluster_size,
        files,
        folders,
    })
}

fn write_dir(
    image: &mut std::fs::File,
    dir: &rules::Node,
    layout: &rules::Layout,
    extras: Option<&[u8]>,
) -> Result<()> {
    let data = rules::directory_data(dir, layout.cluster_size, extras);
    image.seek(SeekFrom::Start(layout.offset_of(dir.first_cluster)))?;
    image.write_all(&data)?;
    for child in dir.children.iter().filter(|child| child.is_dir) {
        write_dir(image, child, layout, None)?;
    }
    Ok(())
}

// ── Reading ───────────────────────────────────────────────────────────────

/// An image open for reading: the boot sector's own numbers, and the file
/// behind them.
struct Open {
    file: std::fs::File,
    volume: rules::Volume,
}

impl Open {
    fn at(path: &Path) -> Result<Self> {
        let mut file = std::fs::File::open(path)?;
        let mut boot = vec![0_u8; rules::SECTOR as usize];
        file.read_exact(&mut boot)?;
        let volume = rules::read_boot(&boot).map_err(anyhow::Error::msg)?;
        Ok(Self { file, volume })
    }

    fn read_at(&mut self, offset: u64, into: &mut [u8]) -> Result<()> {
        self.file.seek(SeekFrom::Start(offset))?;
        self.file.read_exact(into)?;
        Ok(())
    }

    /// The next cluster of a chain, out of the FAT.
    fn next(&mut self, cluster: u32) -> Result<u32> {
        let mut entry = [0_u8; 4];
        self.read_at(self.volume.fat_offset + u64::from(cluster) * 4, &mut entry)?;
        Ok(u32::from_le_bytes(entry))
    }

    /// The clusters of one allocation, in order. A contiguous one is counted
    /// off; anything else follows the FAT.
    fn clusters(&mut self, first: u32, count: Option<u64>, contiguous: bool) -> Result<Vec<u32>> {
        let mut out = Vec::new();
        let mut cluster = first;
        let mut seen = 0_u64;
        while count.is_none_or(|count| seen < count) && self.volume.holds(cluster) {
            out.push(cluster);
            seen += 1;
            if seen > u64::from(self.volume.cluster_count) {
                anyhow::bail!("that image's cluster chain loops");
            }
            cluster = if contiguous {
                cluster + 1
            } else {
                self.next(cluster)?
            };
        }
        Ok(out)
    }

    /// One directory's bytes.
    fn directory(&mut self, first: u32, length: Option<u64>, contiguous: bool) -> Result<Vec<u8>> {
        let count = length.map(|length| length.div_ceil(self.volume.cluster_size));
        let mut data = Vec::new();
        for cluster in self.clusters(first, count, contiguous)? {
            let mut part = vec![0_u8; self.volume.cluster_size as usize];
            let offset = self.volume.offset_of(cluster);
            self.read_at(offset, &mut part)?;
            data.extend_from_slice(&part);
        }
        Ok(data)
    }
}

/// What an image holds.
#[derive(Debug)]
pub struct Listing {
    pub label: String,
    pub cluster_size: u64,
    /// Each path relative to the image's root, whether it is a folder, and
    /// how big a file is.
    pub items: Vec<(String, bool, u64, i64)>,
}

/// Lists an image: its label and everything in it.
pub fn list(image: &Path) -> Result<Listing> {
    let mut open = Open::at(image)?;
    let root = open.directory(open.volume.root_cluster, None, false)?;
    let (label, entries) = rules::read_directory(&root);
    let cluster_size = open.volume.cluster_size;
    let mut items = Vec::new();
    walk_listing(&mut open, entries, "", &mut items)?;
    Ok(Listing {
        label,
        cluster_size,
        items,
    })
}

fn walk_listing(
    open: &mut Open,
    entries: Vec<rules::Found>,
    prefix: &str,
    out: &mut Vec<(String, bool, u64, i64)>,
) -> Result<()> {
    for found in entries {
        let path = if prefix.is_empty() {
            found.name.clone()
        } else {
            format!("{prefix}/{}", found.name)
        };
        out.push((
            path.clone(),
            found.is_dir,
            if found.is_dir { 0 } else { found.size },
            found.modified,
        ));
        if found.is_dir {
            let data = open.directory(found.first_cluster, Some(found.allocated), found.contiguous)?;
            let (_, deeper) = rules::read_directory(&data);
            walk_listing(open, deeper, &path, out)?;
        }
    }
    Ok(())
}

/// What came out of an image.
#[derive(Debug)]
pub struct Extracted {
    pub files: u64,
    pub folders: u64,
    pub bytes: u64,
}

/// Copies everything in an image into a folder.
pub fn extract(
    image: &Path,
    dest: &Path,
    progress: &(dyn Fn(u64, u64) + Send + Sync),
    cancelled: &(dyn Fn() -> bool + Send + Sync),
) -> Result<Extracted> {
    let total: u64 = list(image)?.items.iter().map(|(_, _, size, _)| size).sum();
    let mut open = Open::at(image)?;
    std::fs::create_dir_all(dest)?;
    let mut counted = Extracted {
        files: 0,
        folders: 0,
        bytes: 0,
    };
    let root = open.volume.root_cluster;
    walk_out(
        &mut open,
        root,
        None,
        false,
        dest,
        total,
        &mut counted,
        progress,
        cancelled,
    )?;
    Ok(counted)
}

#[allow(clippy::too_many_arguments)]
fn walk_out(
    open: &mut Open,
    first: u32,
    length: Option<u64>,
    contiguous: bool,
    dir: &Path,
    total: u64,
    counted: &mut Extracted,
    progress: &(dyn Fn(u64, u64) + Send + Sync),
    cancelled: &(dyn Fn() -> bool + Send + Sync),
) -> Result<()> {
    let data = open.directory(first, length, contiguous)?;
    let (_, entries) = rules::read_directory(&data);
    for found in entries {
        // A name out of an image never gets to leave the destination.
        if !rules::is_safe_extract_name(&found.name) {
            continue;
        }
        let target = dir.join(&found.name);
        if found.is_dir {
            std::fs::create_dir_all(&target)?;
            counted.folders += 1;
            walk_out(
                open,
                found.first_cluster,
                Some(found.allocated),
                found.contiguous,
                &target,
                total,
                counted,
                progress,
                cancelled,
            )?;
            continue;
        }
        let mut out = std::fs::File::create(&target)?;
        let count = found.size.div_ceil(open.volume.cluster_size);
        let clusters = open.clusters(found.first_cluster, Some(count), found.contiguous)?;
        let mut left = found.size;
        let mut buffer = vec![0_u8; CHUNK];
        for cluster in clusters {
            if left == 0 {
                break;
            }
            if cancelled() {
                anyhow::bail!("cancelled");
            }
            let mut offset = open.volume.offset_of(cluster);
            let mut in_cluster = open.volume.cluster_size.min(left);
            while in_cluster > 0 {
                let want = usize::try_from(in_cluster).unwrap_or(CHUNK).min(CHUNK);
                open.read_at(offset, &mut buffer[..want])?;
                out.write_all(&buffer[..want])?;
                offset += want as u64;
                in_cluster -= want as u64;
                left -= want as u64;
                counted.bytes += want as u64;
                progress(counted.bytes, total);
            }
        }
        if left > 0 {
            anyhow::bail!("{}: the image ends before the file does", found.name);
        }
        counted.files += 1;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("p5exfat-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_folder_becomes_an_image_a_reader_can_find_its_way_around() {
        let dir = temp_dir("write");
        let source = dir.join("Game");
        std::fs::create_dir_all(source.join("sce_sys")).unwrap();
        std::fs::write(source.join("eboot.bin"), vec![7_u8; 100_000]).unwrap();
        std::fs::write(source.join("sce_sys/param.json"), b"{\"titleId\":\"PPSA1\"}").unwrap();
        let out = dir.join("Game.exfat");

        let written = write(&source, &out, "PS5DATA", 0, &|_, _| {}, &|| false).expect("an image");
        assert_eq!(written.files, 2);
        assert_eq!(written.folders, 1);
        assert!(written.size_bytes >= 8 * rules::MIB);
        assert_eq!(std::fs::metadata(&out).unwrap().len(), written.size_bytes);

        let image = std::fs::read(&out).unwrap();
        // The boot region, and the backup of it.
        assert_eq!(&image[3..11], b"EXFAT   ");
        let at = 12 * rules::SECTOR as usize;
        assert_eq!(&image[at + 3..at + 11], b"EXFAT   ");
        // The checksum sector agrees with the sectors before it.
        let recorded = u32::from_le_bytes(
            image[11 * rules::SECTOR as usize..11 * rules::SECTOR as usize + 4]
                .try_into()
                .unwrap(),
        );
        assert_eq!(
            recorded,
            rules::sum32(&image[..11 * rules::SECTOR as usize], &|byte| {
                byte == 106 || byte == 107 || byte == 112
            })
        );
        // The file's own bytes are in it, where its cluster says.
        assert!(image.windows(16).any(|window| window == [7_u8; 16]));
        assert!(image
            .windows(19)
            .any(|window| window == b"{\"titleId\":\"PPSA1\"}"));
        // And the names are there as UTF-16, the way a directory holds them.
        let utf16: Vec<u8> = "eboot.bin".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert!(image.windows(utf16.len()).any(|window| window == utf16));
    }

    #[test]
    fn an_image_this_core_wrote_reads_back_whole() {
        let dir = temp_dir("round-trip");
        let source = dir.join("Game");
        std::fs::create_dir_all(source.join("sce_sys/deeper")).unwrap();
        std::fs::write(source.join("eboot.bin"), vec![3_u8; 70_000]).unwrap();
        std::fs::write(source.join("sce_sys/param.json"), b"{\"a\":1}").unwrap();
        std::fs::write(source.join("sce_sys/deeper/note.txt"), b"hello").unwrap();
        std::fs::write(source.join("empty.bin"), b"").unwrap();
        let out = dir.join("Game.exfat");
        write(&source, &out, "PS5DATA", 0, &|_, _| {}, &|| false).expect("an image");

        // Listed: the label, and every path with its size.
        let listing = list(&out).expect("a listing");
        assert_eq!(listing.label, "PS5DATA");
        let mut paths: Vec<(String, bool, u64)> = listing
            .items
            .iter()
            .map(|(path, is_dir, size, _)| (path.clone(), *is_dir, *size))
            .collect();
        paths.sort();
        assert_eq!(
            paths,
            vec![
                ("eboot.bin".to_string(), false, 70_000),
                ("empty.bin".to_string(), false, 0),
                ("sce_sys".to_string(), true, 0),
                ("sce_sys/deeper".to_string(), true, 0),
                ("sce_sys/deeper/note.txt".to_string(), false, 5),
                ("sce_sys/param.json".to_string(), false, 7),
            ]
        );

        // And extracted: the same bytes, in the same shape.
        let back = dir.join("out");
        let extracted = extract(&out, &back, &|_, _| {}, &|| false).expect("extracted");
        assert_eq!(extracted.files, 4);
        assert_eq!(extracted.folders, 2);
        assert_eq!(extracted.bytes, 70_000 + 7 + 5);
        assert_eq!(std::fs::read(back.join("eboot.bin")).unwrap(), vec![3_u8; 70_000]);
        assert_eq!(
            std::fs::read(back.join("sce_sys/param.json")).unwrap(),
            b"{\"a\":1}"
        );
        assert_eq!(
            std::fs::read(back.join("sce_sys/deeper/note.txt")).unwrap(),
            b"hello"
        );
        assert_eq!(std::fs::read(back.join("empty.bin")).unwrap().len(), 0);
    }

    #[test]
    fn anything_that_is_not_an_image_says_so() {
        let dir = temp_dir("not-an-image");
        let file = dir.join("nope.exfat");
        std::fs::write(&file, vec![0_u8; 4096]).unwrap();
        assert!(list(&file).unwrap_err().to_string().contains("not an exFAT"));
        assert!(extract(&file, &dir.join("out"), &|_, _| {}, &|| false).is_err());
    }

    #[test]
    fn one_file_becomes_the_only_thing_in_the_image() {
        let dir = temp_dir("one-file");
        let file = dir.join("dump.bin");
        std::fs::write(&file, vec![1_u8; 2048]).unwrap();
        let out = dir.join("dump.exfat");
        let written =
            write(&file, &out, "PS5DATA", 32 * rules::MIB, &|_, _| {}, &|| false).expect("an image");
        assert_eq!(written.files, 1);
        assert_eq!(written.folders, 0);
        // The size asked for is kept when the content fits in it.
        assert_eq!(written.size_bytes, 32 * rules::MIB);
    }

    #[test]
    fn progress_counts_the_file_data_and_a_cancel_stops_it() {
        let dir = temp_dir("progress");
        let source = dir.join("src");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(source.join("a.bin"), vec![0_u8; 1000]).unwrap();
        std::fs::write(source.join("b.bin"), vec![0_u8; 2000]).unwrap();

        let seen = std::sync::Mutex::new(Vec::new());
        let written = write(
            &source,
            &dir.join("out.exfat"),
            "PS5DATA",
            0,
            &|done, total| {
                if let Ok(mut seen) = seen.lock() {
                    seen.push((done, total));
                }
            },
            &|| false,
        )
        .expect("an image");
        assert_eq!(written.files, 2);
        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen.last(), Some(&(3000, 3000)));

        // A cancelled build stops rather than finishing quietly.
        let stopped = write(
            &source,
            &dir.join("stopped.exfat"),
            "PS5DATA",
            0,
            &|_, _| {},
            &|| true,
        );
        assert!(stopped.is_err());
    }

    #[test]
    fn a_name_exfat_cannot_hold_is_refused_before_anything_is_written() {
        let dir = temp_dir("bad-name");
        let source = dir.join("src");
        std::fs::create_dir_all(&source).unwrap();
        // A colon is not allowed in an exFAT name, and is a legal file name
        // on Linux.
        std::fs::write(source.join("a:b.bin"), b"x").unwrap();
        let out = dir.join("out.exfat");
        let refused = write(&source, &out, "PS5DATA", 0, &|_, _| {}, &|| false);
        assert!(refused.unwrap_err().to_string().contains("exFAT does not allow"));
        assert!(!out.exists(), "nothing is written when a name is refused");
    }
}
