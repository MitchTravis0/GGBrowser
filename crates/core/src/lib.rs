//! In-memory index of file names, with search, ranking, filters and a saved form.
//!
//! Nothing here touches a real drive or depends on an operating system.

#![forbid(unsafe_code)]

mod fold;
mod index;
mod live;
mod order;
mod query;
mod search;
mod space;
mod store;
mod twins;
mod visible;

pub use fold::fold_char;
pub use index::{BuildError, Entry, Index, IndexBuilder};
pub use live::{Change, Found, Left, Live, Name, Seen};
pub use order::{By, Order, Rank, natural};
pub use query::{Query, QueryError};
pub use search::Results;
pub use space::Share;
pub use store::LoadError;
pub use visible::Visible;
