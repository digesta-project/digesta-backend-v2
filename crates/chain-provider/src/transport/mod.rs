//! Provider execution, its errors and the reads it answers.

mod api;
mod error;
pub mod execution;

pub use api::ProviderApi;
pub use error::{Error, Result};
