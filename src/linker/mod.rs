mod input;
pub use input::{expand_inputs, load_objects_with_requests_paths, resolve_lib_inputs};
#[cfg(test)]
pub(crate) use input::{is_ar_archive, parse_ar_members};

mod symbols;
pub use symbols::{inject_define_symbols, select_archive_members};

mod pipeline;
pub use pipeline::run;

#[cfg(test)]
mod tests;
