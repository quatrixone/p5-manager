//! Lists an exFAT image, so an image made elsewhere can be checked against
//! this reader:
//!
//!   cargo run -p p5-api --example read-exfat -- image.exfat
fn main() {
    let path = std::env::args().nth(1).unwrap_or_default();
    match p5_api::exfat::list(std::path::Path::new(&path)) {
        Ok(listing) => {
            println!(
                "label {:?}, {} KiB clusters, {} item(s)",
                listing.label,
                listing.cluster_size / 1024,
                listing.items.len()
            );
            for (path, is_dir, size, _) in listing.items {
                println!(
                    "  {} {}{}",
                    if is_dir { "d" } else { "-" },
                    path,
                    if is_dir {
                        String::new()
                    } else {
                        format!(" ({size} B)")
                    }
                );
            }
        }
        Err(e) => eprintln!("{e}"),
    }
}
