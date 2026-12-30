//! The core of My FTP: connections, listings and transfers. No user interface.
//!
//! [`Connector`] opens connections to one server. Every connection is a [`Remote`], whatever protocol is behind it.
//! [`Upload`] and [`Download`] move single files over a [`Line`], which reconnects by itself.
//!
//! For a user interface: [`Browser`] is the connection somebody is looking through, [`Queue`] transfers whole folders
//! in the background, several files at once, [`Edit`] keeps an open file and its original together. [`Servers`] and [`Secrets`] remember.

pub mod address;
mod browser;
mod connect;
mod edit;
mod error;
mod ftp;
pub mod local;
mod models;
mod names;
mod pack;
pub mod path;
mod pipe;
mod pretend;
mod progress;
mod queue;
mod remote;
mod secrets;
mod servers;
mod sftp;
mod tls;
mod transfer;
mod tree;
mod trust;
mod update;

pub use address::Address;
pub use browser::Browser;
pub use connect::Connector;
pub use edit::Edit;
pub use error::{CertificateProblem, Error, Result, Side};
pub use models::{Account, Entry, Kind, Protocol};
pub use progress::{Progress, Speed};
pub use queue::{Answer, Ask, Change, Clash, Comparison, Difference, Direction, Job, Order, Queue, State, Summary};
pub use remote::{Move, Remote};
pub use secrets::{Keyring, Memory, Secrets};
pub use servers::{Server, Servers};
pub use transfer::{Download, Line, Upload};
pub use tree::remove_tree;
pub use trust::Trust;
pub use update::newer_version;
