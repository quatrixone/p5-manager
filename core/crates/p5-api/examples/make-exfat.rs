//! Writes an exFAT image, so one made here can be checked with the
//! reference tools (`fsck.exfat`) and against other readers:
//!
//!   cargo run -p p5-api --example make-exfat -- <folder> <image.exfat>
fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (Some(source), Some(out)) = (args.get(1), args.get(2)) else {
        eprintln!("usage: make-exfat <folder> <image.exfat>");
        return;
    };
    match p5_api::exfat::write(
        std::path::Path::new(source),
        std::path::Path::new(out),
        "PS5DATA",
        0,
        &|_, _| {},
        &|| false,
    ) {
        Ok(written) => println!(
            "{} files, {} folders, {} bytes, {} KiB clusters",
            written.files,
            written.folders,
            written.size_bytes,
            written.cluster_size / 1024
        ),
        Err(e) => eprintln!("{e}"),
    }
}
