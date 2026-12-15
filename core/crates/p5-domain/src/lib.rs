//! What P5 Manager knows, with nothing it talks to: the console row's shape,
//! the settings bundle two installations exchange, the Remote Play pairing,
//! and the Device Discovery Protocol's messages. Every rule in here is
//! testable without a console, a disk or a network.

// An unwrap inside a test is how that test asserts; the lint is there for the
// paths that ship.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

pub mod archive;
pub mod builtins;
pub mod bundle;
pub mod catalog;
pub mod catalog_links;
pub mod ddp;
pub mod download;
pub mod exfat;
pub mod forge_cli;
pub mod install;
pub mod lan;
pub mod library;
pub mod links;
pub mod localpath;
pub mod news;
pub mod pairing;
pub mod payload;
pub mod profile;
pub mod ps4_save;
pub mod queue;
pub mod ranges;
pub mod remoteplay;
pub mod rp_pair;
pub mod save_mounter;
pub mod sequence;
pub mod sfo;
pub mod smb;
pub mod store;
pub mod update;
pub mod upload;

pub use profile::PROFILE_COLUMNS;
