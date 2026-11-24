mod fs;
mod opened_file;
mod sparse;

pub use fs::{FilesystemStorage, FilesystemStorageFactory};
pub use opened_file::OurFileExt;

#[cfg(all(test, unix))]
pub(crate) use opened_file::punch_hole;
