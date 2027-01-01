//! M3: MCP araçlarının arkasındaki salt okunur sorgu servisi.
//!
//! * [`Service`]: `search_knowledge`, `get_item`, `get_source_status` mantığı. SDK'yı bilmez; `cvm-mcp` yalnızca
//!   taşıma ve hata biçimi ekler.
//! * Her cevap TEK bir yayına bağlıdır ve hangisi olduğunu söyler (`snapshot_id`, `as_of`).
//! * Kapsam (`Scope`) servisin kuruluşunda verilir; istekteki süzgeçler onu yalnızca daraltabilir.

mod cursor;
mod error;
mod links;
mod rank;
mod request;
mod response;
mod service;

pub use error::{ErrorCode, QueryError};
pub use request::*;
pub use response::*;
pub use service::Service;
