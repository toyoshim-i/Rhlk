use thiserror::Error;
use crate::resolver::SectionKind;

#[derive(Debug, Error)]
pub enum WriterError {
    #[error("relocation target address is odd: {offset:#x}")]
    RelocationTargetAddressIsOdd { offset: u32 },
}

#[derive(Debug, Clone, Copy)]
pub enum OutputFormat {
    X,
    R,
    Mcs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelocationCheck {
    Strict,
    Skip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BssPolicy {
    Include,
    Omit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SymbolTablePolicy {
    Keep,
    Cut,
}

#[derive(Debug, Clone, Copy)]
pub struct OutputOptions {
    pub format: OutputFormat,
    pub relocation_check: RelocationCheck,
    pub bss_policy: BssPolicy,
    pub symbol_table: SymbolTablePolicy,
    pub base_address: u32,
    pub load_mode: u8,
    pub section_info: bool,
    pub g2lk_mode: bool,
    pub compat: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct GlobalSymbolAddr {
    pub section: SectionKind,
    pub addr: u32,
}

#[derive(Clone, Copy, Debug)]
pub struct ExprEntry {
    pub stat: i16,
    pub value: i32,
}
