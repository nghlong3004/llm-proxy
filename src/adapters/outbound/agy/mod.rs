//! Native Antigravity/Cloud Code provider. No external proxy or agent process is executed.
//!
//! Wire-contract reference: antigravity-claude-proxy, revision
//! 7c672fdc6fa62fcd50e8f75df5644dad6a63c2dc, src/format/request-converter.js and
//! src/cloudcode/streaming-handler.js (MIT, Copyright (c) 2024 Badri Narayanan S).
//! This implementation deliberately does not port prompt rewriting, model substitution,
//! fabricated signatures, endpoint retries, or permissive schema rewriting.
pub mod account_usage;
pub mod client;
pub mod error;
pub mod reasoning;
pub mod request;
pub mod stream;
