use anyhow::{bail, Result};

use crate::format::obj::ObjectFile;
use crate::layout::LayoutPlan;
use crate::resolver::{ObjectSummary, SectionKind};
use super::{
    link_initialized_sections, usize_to_u32_saturating, extend_data_for_g2lk, section_total,
    build_global_symbol_addrs_with_g2lk, patch_opaque_commands, ctor_dtor, bss_common_stack_total,
    put_u32_be,
};

pub fn build_r_payload(
    objects: &[ObjectFile],
    summaries: &[ObjectSummary],
    layout: &LayoutPlan,
    omit_bss: bool,
    g2lk_mode: bool,
) -> Result<Vec<u8>> {
    let mut linked = link_initialized_sections(
        objects,
        summaries,
        layout,
        &[SectionKind::Text, SectionKind::Data, SectionKind::RData, SectionKind::RLData],
    )?;

    let text_size = linked
        .get(&SectionKind::Text)
        .map_or(0, |v| usize_to_u32_saturating(v.len()));
    let data_size = linked
        .get(&SectionKind::Data)
        .map_or(0, |v| usize_to_u32_saturating(v.len()));
    let (data_size, g2lk_synth) = extend_data_for_g2lk(&mut linked, objects, g2lk_mode, text_size, data_size);
    let bss_only = section_total(layout, SectionKind::Bss);
    let common_only = section_total(layout, SectionKind::Common);
    let global_symbol_addrs = build_global_symbol_addrs_with_g2lk(
        summaries,
        layout,
        text_size,
        data_size,
        bss_only,
        common_only,
        g2lk_synth,
    );
    patch_opaque_commands(
        &mut linked,
        objects,
        summaries,
        layout,
        &global_symbol_addrs,
    );
    ctor_dtor::patch_ctor_dtor_tables(&mut linked, objects, layout, &global_symbol_addrs, text_size)?;

    let mut payload = Vec::new();
    for section in [
        SectionKind::Text,
        SectionKind::Data,
        SectionKind::RData,
        SectionKind::RLData,
    ] {
        if let Some(bytes) = linked.get(&section) {
            payload.extend_from_slice(bytes);
        }
    }

    if !omit_bss {
        let total = usize::try_from(bss_common_stack_total(layout)).unwrap_or(usize::MAX);
        payload.resize(payload.len() + total, 0);
    }

    Ok(payload)
}

pub fn patch_mcs_size(payload: &mut [u8], bss_size: u32) -> Result<()> {
    if payload.len() < 14 {
        bail!("not MACS format");
    }
    if &payload[0..4] != b"MACS" || &payload[4..8] != b"DATA" {
        bail!("not MACS format");
    }
    let total_size = u32::try_from(payload.len())
        .unwrap_or(u32::MAX)
        .saturating_add(bss_size);
    put_u32_be(payload, 10, total_size);
    Ok(())
}
