use crate::layout::LayoutPlan;
use crate::resolver::{ObjectSummary, SectionKind};
use super::{section_total, build_global_symbol_addrs};
use anyhow::{bail, Result};

pub fn patch_section_size_info(
    payload: &mut [u8],
    r_format: bool,
    summaries: &[ObjectSummary],
    layout: &LayoutPlan,
) -> Result<()> {
    let text_size = section_total(layout, SectionKind::Text);
    let data_size = section_total(layout, SectionKind::Data);
    let bss_only = section_total(layout, SectionKind::Bss);
    let common_only = section_total(layout, SectionKind::Common);
    let addrs = build_global_symbol_addrs(summaries, layout, text_size, data_size, bss_only, common_only);
    let Some(sym) = addrs.get(b"___size_info".as_slice()) else {
        bail!("section info symbol is missing: ___size_info");
    };
    if sym.section != SectionKind::Data {
        bail!("section info symbol must be in data: ___size_info");
    }

    let roff_tbl_size = if r_format {
        0
    } else if payload.len() >= 28 && payload[0] == b'H' && payload[1] == b'U' {
        u32::from_be_bytes([payload[24], payload[25], payload[26], payload[27]])
    } else {
        0
    };
    let values = [
        text_size,
        data_size,
        section_total(layout, SectionKind::Bss),
        section_total(layout, SectionKind::Common),
        section_total(layout, SectionKind::Stack),
        section_total(layout, SectionKind::RData),
        section_total(layout, SectionKind::RBss),
        section_total(layout, SectionKind::RCommon),
        section_total(layout, SectionKind::RStack),
        section_total(layout, SectionKind::RLData),
        section_total(layout, SectionKind::RLBss),
        section_total(layout, SectionKind::RLCommon),
        section_total(layout, SectionKind::RLStack),
        roff_tbl_size,
    ];
    let write_pos = if r_format {
        sym.addr as usize
    } else {
        64usize.saturating_add(sym.addr as usize)
    };
    let need = write_pos.saturating_add(values.len() * 4);
    if need > payload.len() {
        bail!("section info region overflows output payload");
    }
    let mut p = write_pos;
    for v in values {
        payload[p..p + 4].copy_from_slice(&v.to_be_bytes());
        p += 4;
    }
    Ok(())
}
