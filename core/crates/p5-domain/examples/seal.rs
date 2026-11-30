//! Seals one link the way the catalog publishes them, so the Node
//! implementation and this one can be checked against each other:
//!
//!   cargo run -p p5-domain --example seal -- https://files.test/a.pkg
fn main() {
    let link = std::env::args().nth(1).unwrap_or_default();
    match p5_domain::catalog_links::encrypt(&link) {
        Ok(sealed) => println!("{sealed}"),
        Err(e) => eprintln!("{e}"),
    }
}
