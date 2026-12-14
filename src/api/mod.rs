//! The local application API: one typed operation catalog, private IPC,
//! authenticated callers, scoped events and terminal grants.

pub mod approvals;
pub mod catalog;
pub mod error;
pub mod grants;
mod profile;

#[cfg(unix)]
pub mod client;
#[cfg(unix)]
mod server;
#[cfg(not(unix))]
mod unsupported;

pub use error::{ApiError, ClientError, RpcFailure};
pub use profile::Profile;

#[cfg(unix)]
pub use client::{Client, read_owner_token};
#[cfg(unix)]
pub use server::{ApiServer, Caller, HostStartError};

#[cfg(not(unix))]
pub use unsupported::{ApiServer, Caller, Client, HostStartError, read_owner_token};
