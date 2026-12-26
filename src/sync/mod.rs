//! Synced workspaces: carrying a workspace from one machine to another.
//!
//! Code travels as git objects (`git::snapshot`), ownership is decided by the
//! host's store (`data::sync`), and everything else goes in a `bundle`.

pub mod bundle;
pub mod host;
pub mod origin;
pub mod send;
