//! Everything the core says to a console and hears back: the Device Discovery
//! Protocol over UDP, the TCP probes that tell whether a payload loader is up,
//! sending a payload to that loader, and PS5 Dump Forge's own API - the one
//! program that does the work on the console.

// An unwrap inside a test is how that test asserts; the lint is there for the
// paths that ship.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

pub mod ddp;
pub mod forge;
pub mod forge_host;
pub mod ftp;
pub mod lan;
pub mod logserver;
pub mod probe;
pub mod save_mounter;
pub mod shadowmount;
pub mod smb;
pub mod zftpd;

pub use forge::{request as forge_request, FORGE_PORT};
pub use probe::{discover, port_open, status, ELF_LOADER_PORT};
