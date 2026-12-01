//! The local application API: one typed operation catalog, private IPC,
//! authenticated callers, scoped events and terminal grants.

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

pub use error::ApiError;
pub use profile::Profile;

#[cfg(unix)]
pub use client::{Client, ClientError, RpcFailure, read_owner_token};
#[cfg(unix)]
pub use server::{ApiServer, Caller, HostStartError};

#[cfg(not(unix))]
pub use unsupported::{
    ApiServer, Caller, Client, ClientError, HostStartError, RpcFailure, read_owner_token,
};
