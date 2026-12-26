//! Synced workspaces: carrying a workspace from one machine to another.
//!
//! Code travels as git objects (`git::snapshot`), ownership is decided by the
//! host's store (`data::sync`), and everything else goes in a `bundle`.
//!
//! `send` and `handover` are the machine being left, `pickup` the one moved
//! to, and `host` what the host does for both, reached through a `link`.

pub mod archive;
pub mod bundle;
pub mod handover;
pub mod host;
pub mod link;
pub mod lock;
pub mod origin;
pub mod pickup;
pub mod send;
