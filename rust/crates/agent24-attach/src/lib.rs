//! Attached modules: the on-disk registry, the live registry, the handshake
//! listener, and the `module.timing/1` bridge. HTTP routes and
//! `DaemonAttachGrantBuilder` stay in the daemon; the registry asks an
//! [`attach_registry::AttachGrantBuilder`] for each admission.

pub mod attach_listener;
pub mod attach_registry;
pub mod attached;
pub mod module_timing;
