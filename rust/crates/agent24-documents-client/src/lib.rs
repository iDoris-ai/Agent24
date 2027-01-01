//! The desktop uses the module's client binary for both file imports and
//! document operations. The host owns authentication, while [`Transport`]
//! carries the requests constructed here.

pub mod http;
pub mod import;
pub mod ops;
pub mod response;
pub mod transport;

pub use import::{CHUNK_BYTES, Progress, import_file};
pub use ops::{call, refused, route};
pub use response::{ApiError, Response, to_response};
pub use transport::{Method, Reply, Request, Transport};
