//! Archives: which kind a file is, what it unpacks into, and which program
//! unpacks it. The core carries no decompressor of its own - the same choice
//! as conversion, where PS5 Dump Forge does the work: 7-Zip, unar, unrar and
//! tar are the tools, and this says how to call them. The twin of the extract
//! half of `backend/src/routes/convert.js`.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    SevenZip,
    Rar,
    Zip,
    TarGz,
    Tar,
    /// An exFAT image. No tool unpacks one: the core reads it itself, which
    /// is why it needs no mount and no privileges.
    Exfat,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SevenZip => "7z",
            Self::Rar => "rar",
            Self::Zip => "zip",
            Self::TarGz => "tgz",
            Self::Tar => "tar",
            Self::Exfat => "exfat",
        }
    }
}

/// The kind of archive a name says it is, or nothing when the app will not
/// unpack it.
pub fn detect(name: &str) -> Option<Kind> {
    let name = name.to_ascii_lowercase();
    if name.ends_with(".7z") || split_volume(&name, ".7z.").is_some() {
        return Some(Kind::SevenZip);
    }
    if name.ends_with(".rar") || rar_volume(&name) {
        return Some(Kind::Rar);
    }
    if name.ends_with(".zip") {
        return Some(Kind::Zip);
    }
    if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        return Some(Kind::TarGz);
    }
    if name.ends_with(".tar") {
        return Some(Kind::Tar);
    }
    if name.ends_with(".exfat") {
        return Some(Kind::Exfat);
    }
    None
}

/// `name.7z.001` and its kin: the part after the marker is all digits.
fn split_volume(name: &str, marker: &str) -> Option<()> {
    let (_, tail) = name.rsplit_once(marker)?;
    if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) {
        Some(())
    } else {
        None
    }
}

/// `.r00`, and `.partN.rar`, which the first branch of `detect` already has.
fn rar_volume(name: &str) -> bool {
    let Some((_, tail)) = name.rsplit_once(".r") else {
        return false;
    };
    tail.len() >= 2 && tail.bytes().all(|b| b.is_ascii_digit())
}

/// The folder an archive unpacks into: its name without the extension, and
/// without the volume number, so every part lands in one place.
pub fn strip_extension(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    // The longest suffix first, so ".tar.gz" does not become ".tar".
    for suffix in [".tar.gz", ".tgz", ".tar", ".7z", ".zip", ".rar", ".exfat"] {
        if let Some(head) = lower.strip_suffix(suffix) {
            let head = &name[..head.len()];
            // ".part3" belongs to the volume, not to the name.
            return strip_part_number(head);
        }
    }
    // A volume: ".7z.002", ".r01".
    if let Some((head, tail)) = lower.rsplit_once('.') {
        if tail.bytes().all(|b| b.is_ascii_digit()) || rar_volume(&lower) {
            return strip_extension(&name[..head.len()]);
        }
    }
    name.to_string()
}

fn strip_part_number(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    match lower.rsplit_once(".part") {
        Some((head, tail)) if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) => {
            name[..head.len()].to_string()
        }
        _ => name.to_string(),
    }
}

/// Which programs are on this machine. 7-Zip is the one that is always
/// assumed; the others only change how a rar is opened.
#[derive(Debug, Default, Clone, Copy)]
pub struct Tools {
    pub unar: bool,
    pub unrar: bool,
}

/// The program to run and the arguments to run it with.
#[derive(Debug, PartialEq, Eq)]
pub struct Command {
    pub program: &'static str,
    pub args: Vec<String>,
}

/// Whether a kind is one an outside program unpacks. An exFAT image is not:
/// the core reads it itself.
pub fn needs_a_tool(kind: Kind) -> bool {
    kind != Kind::Exfat
}

/// What `unrar-ps5` (bizkut) reads when it is sent to a console: the one
/// archive to unpack, where it is, where it goes, and its password. Written
/// to `/data/unrar/config.ini` before the payload is sent. `delete_after`
/// makes the payload remove the archive once it is unpacked, which is also
/// how this app sees that it finished.
///
/// The key names and their order are that payload's own; the upstream Python
/// of ChillQuant/direct-stream-ps5 (MIT) writes the same file.
pub fn console_unrar_config(
    filename: &str,
    archive_location: &str,
    extract_location: &str,
    password: &str,
    delete_after: bool,
) -> anyhow::Result<String> {
    if password.contains(['\r', '\n']) {
        anyhow::bail!("an archive password cannot have a line break in it");
    }
    if filename.is_empty() || filename.contains(['\r', '\n', '/', '\\']) || filename.contains("..") {
        anyhow::bail!("{filename} is not one file in one folder");
    }
    Ok(format!(
        "filename={filename}\n\
         archive_location={archive_location}\n\
         archive_password={password}\n\
         delete_after={}\n\
         extract_location={extract_location}\n\
         threads=0\n\
         nice=-20\n\
         cpu_mask=0\n\
         progress=10\n",
        u8::from(delete_after),
    ))
}

/// How to unpack this archive into that folder. A password is passed on the
/// command line, as every one of these tools wants it.
pub fn command(kind: Kind, archive: &str, destination: &str, password: &str, tools: Tools) -> Command {
    // -bb1 lists each file, -bsp1 puts "NN%" on stdout so the queue can show
    // progress.
    let seven_zip = || {
        let mut args = vec!["x".to_string()];
        if !password.is_empty() {
            args.push(format!("-p{password}"));
        }
        args.extend([
            archive.to_string(),
            format!("-o{destination}"),
            "-y".into(),
            "-bb1".into(),
            "-bsp1".into(),
        ]);
        Command { program: "7z", args }
    };
    match kind {
        Kind::SevenZip | Kind::Zip => seven_zip(),
        Kind::Rar if tools.unar => {
            // Debian's unrar-free does not take the proprietary switches, so
            // unar is preferred where it exists.
            let mut args = vec![
                "-o".to_string(),
                destination.to_string(),
                "-f".into(),
                "-D".into(),
            ];
            if !password.is_empty() {
                args.push("-p".into());
                args.push(password.to_string());
            }
            args.push(archive.to_string());
            Command {
                program: "unar",
                args,
            }
        }
        Kind::Rar if tools.unrar => {
            let mut args = vec!["x".to_string(), "-o+".into(), "-y".into()];
            // "-p-" is unrar's "there is no password", which stops it waiting
            // for one on a terminal nobody is watching.
            args.push(if password.is_empty() {
                "-p-".to_string()
            } else {
                format!("-p{password}")
            });
            args.push(archive.to_string());
            args.push(format!("{destination}/"));
            Command {
                program: "unrar",
                args,
            }
        }
        // The Windows package has no unrar, and 7-Zip reads rar as well.
        Kind::Rar => seven_zip(),
        Kind::TarGz => Command {
            program: "tar",
            args: vec![
                "-xzvf".into(),
                archive.to_string(),
                "-C".into(),
                destination.to_string(),
            ],
        },
        Kind::Tar => Command {
            program: "tar",
            args: vec![
                "-xvf".into(),
                archive.to_string(),
                "-C".into(),
                destination.to_string(),
            ],
        },
        // Nothing to run: the caller reads the image itself.
        Kind::Exfat => Command {
            program: "",
            args: Vec::new(),
        },
    }
}

/// The last percentage in a line of a tool's output. 7-Zip, unrar and unar
/// all write one, and they all overwrite the same line with `\r`.
pub fn percent_in(line: &str) -> Option<u8> {
    let bytes = line.as_bytes();
    let mut found = None;
    for (at, _) in line.char_indices().filter(|(_, c)| *c == '%') {
        let digits = bytes[..at]
            .iter()
            .rev()
            .take_while(|b| b.is_ascii_digit())
            .count();
        if digits == 0 {
            continue;
        }
        if let Ok(value) = line[at - digits..at].parse::<u16>() {
            found = Some(value.min(100) as u8);
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_console_payload_is_told_one_archive_and_nothing_else() {
        let config =
            console_unrar_config("Game.rar", "/data/homebrew", "/data/homebrew", "secret", true).unwrap();
        assert!(config.starts_with("filename=Game.rar\n"));
        assert!(config.contains("archive_location=/data/homebrew\n"));
        assert!(config.contains("archive_password=secret\n"));
        assert!(config.contains("delete_after=1\n"));
        assert!(config.contains("extract_location=/data/homebrew\n"));
        assert!(config.ends_with("progress=10\n"));
        assert!(console_unrar_config("Game.rar", "/data", "/data", "", false)
            .unwrap()
            .contains("delete_after=0\n"));
        // A name that is a path, or a password that would end the line, would
        // let the config say something it was not asked to.
        assert!(console_unrar_config("../Game.rar", "/data", "/data", "", true).is_err());
        assert!(console_unrar_config("sub/Game.rar", "/data", "/data", "", true).is_err());
        assert!(console_unrar_config("", "/data", "/data", "", true).is_err());
        assert!(console_unrar_config("Game.rar", "/data", "/data", "a\nfilename=x", true).is_err());
    }

    #[test]
    fn a_name_says_what_kind_of_archive_it_is() {
        assert_eq!(detect("game.7z"), Some(Kind::SevenZip));
        assert_eq!(detect("game.7z.001"), Some(Kind::SevenZip));
        assert_eq!(detect("game.ZIP"), Some(Kind::Zip));
        assert_eq!(detect("game.rar"), Some(Kind::Rar));
        assert_eq!(detect("game.part2.rar"), Some(Kind::Rar));
        assert_eq!(detect("game.r00"), Some(Kind::Rar));
        assert_eq!(detect("game.tar.gz"), Some(Kind::TarGz));
        assert_eq!(detect("game.tgz"), Some(Kind::TarGz));
        assert_eq!(detect("game.tar"), Some(Kind::Tar));
        assert_eq!(detect("Game.exfat"), Some(Kind::Exfat));
        assert_eq!(detect("game.pkg"), None);
        assert_eq!(detect("game.7z.part"), None);
    }

    #[test]
    fn every_volume_of_one_archive_unpacks_into_one_folder() {
        assert_eq!(strip_extension("Game Name.zip"), "Game Name");
        assert_eq!(strip_extension("Game.tar.gz"), "Game");
        assert_eq!(strip_extension("Game.7z.003"), "Game");
        assert_eq!(strip_extension("Game.part12.rar"), "Game");
        assert_eq!(strip_extension("Game.r05"), "Game");
        // A dot in the name is not an extension.
        assert_eq!(strip_extension("Game v1.09.zip"), "Game v1.09");
        assert_eq!(strip_extension("Game.exfat"), "Game");
        assert_eq!(strip_extension("plain"), "plain");
    }

    #[test]
    fn seven_zip_unpacks_what_it_can_and_a_password_comes_first() {
        let plain = command(Kind::Zip, "/a/game.zip", "/out", "", Tools::default());
        assert_eq!(plain.program, "7z");
        assert_eq!(plain.args[0], "x");
        assert_eq!(plain.args[1], "/a/game.zip");
        assert!(plain.args.contains(&"-o/out".to_string()));
        // Progress is asked for, so the queue has something to show.
        assert!(plain.args.contains(&"-bsp1".to_string()));

        let locked = command(Kind::SevenZip, "/a/g.7z", "/out", "hunter2", Tools::default());
        assert_eq!(locked.args[1], "-phunter2");
    }

    #[test]
    fn a_rar_goes_to_whichever_tool_this_machine_has() {
        let unar = command(
            Kind::Rar,
            "/a/g.rar",
            "/out",
            "pw",
            Tools {
                unar: true,
                unrar: true,
            },
        );
        assert_eq!(unar.program, "unar");
        assert_eq!(unar.args.last().map(String::as_str), Some("/a/g.rar"));
        assert!(unar.args.contains(&"pw".to_string()));

        let unrar = command(
            Kind::Rar,
            "/a/g.rar",
            "/out",
            "",
            Tools {
                unar: false,
                unrar: true,
            },
        );
        assert_eq!(unrar.program, "unrar");
        // Without this it waits for a password nobody can type.
        assert!(unrar.args.contains(&"-p-".to_string()));

        // Neither: 7-Zip reads rar too, which is what the Windows package has.
        let fallback = command(Kind::Rar, "/a/g.rar", "/out", "", Tools::default());
        assert_eq!(fallback.program, "7z");
    }

    #[test]
    fn an_exfat_image_needs_no_program_at_all() {
        assert!(!needs_a_tool(Kind::Exfat));
        assert!(needs_a_tool(Kind::Zip));
        assert!(needs_a_tool(Kind::Rar));
        assert_eq!(
            command(Kind::Exfat, "/a/g.exfat", "/out", "", Tools::default()).program,
            ""
        );
    }

    #[test]
    fn tar_is_told_where_to_unpack() {
        let gz = command(Kind::TarGz, "/a/g.tar.gz", "/out", "", Tools::default());
        assert_eq!(gz.program, "tar");
        assert_eq!(gz.args, vec!["-xzvf", "/a/g.tar.gz", "-C", "/out"]);
        let plain = command(Kind::Tar, "/a/g.tar", "/out", "", Tools::default());
        assert_eq!(plain.args[0], "-xvf");
    }

    #[test]
    fn progress_is_the_last_percentage_a_tool_printed() {
        assert_eq!(percent_in(" 42% 3 - game/eboot.bin"), Some(42));
        // A line the tool overwrote carries several; the newest is the last.
        assert_eq!(percent_in("\r 10%\r 20%\r 35%"), Some(35));
        assert_eq!(percent_in("100%"), Some(100));
        assert_eq!(percent_in("no numbers here"), None);
        assert_eq!(percent_in("%"), None);
        // Nonsense from a tool is clamped rather than wrapped.
        assert_eq!(percent_in("4000%"), Some(100));
    }
}
