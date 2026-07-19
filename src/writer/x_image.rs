use std::collections::BTreeMap;
use anyhow::{bail, Result};

use crate::format::obj::ObjectFile;
use crate::layout::LayoutPlan;
use crate::resolver::{ObjectSummary, SectionKind, Symbol};
use super::{
    link_initialized_sections, usize_to_u32_saturating, extend_data_for_g2lk, section_total,
    build_global_symbol_addrs_with_g2lk, patch_opaque_commands, ctor_dtor, build_relocation_table,
    build_scd_passthrough, resolve_exec_address, G2lkSyntheticSymbols,
    CTOR_LIST_SYM, DTOR_LIST_SYM,
};

#[derive(Clone, Copy)]
pub struct XHeader {
    pub text_size: u32,
    pub data_size: u32,
    pub bss_size: u32,
    pub reloc_size: u32,
    pub symbol_size: u32,
    pub scd_line_size: u32,
    pub scd_info_size: u32,
    pub scd_name_size: u32,
    pub exec: u32,
}

pub fn build_x_image_with_options(
    objects: &[ObjectFile],
    summaries: &[ObjectSummary],
    layout: &LayoutPlan,
    include_symbols: bool,
    g2lk_mode: bool,
) -> Result<Vec<u8>> {
    if objects.len() != summaries.len() || objects.len() != layout.placements.len() {
        bail!("internal mismatch: objects/summaries/layout length differs");
    }

    let mut linked = link_initialized_sections(
        objects,
        summaries,
        layout,
        &[SectionKind::Text, SectionKind::Data],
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
    let stack_only = section_total(layout, SectionKind::Stack);
    let bss_size = bss_only
        .saturating_add(common_only)
        .saturating_add(stack_only);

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

    let text = linked.get(&SectionKind::Text).cloned().unwrap_or_default();
    let data = linked.get(&SectionKind::Data).cloned().unwrap_or_default();

    let symbol_data = if include_symbols {
        build_symbol_table(
            summaries,
            layout,
            text_size,
            data_size,
            bss_only,
            common_only,
            g2lk_synth,
        )
    } else {
        Vec::new()
    };
    let symbol_size = usize_to_u32_saturating(symbol_data.len());
    let reloc_table = build_relocation_table(objects, summaries, layout, text_size, &global_symbol_addrs)?;
    let reloc_size = usize_to_u32_saturating(reloc_table.len());
    let (scd_line, scd_info, scd_name) = build_scd_passthrough(objects, summaries, layout)?;
    let scd_line_size = usize_to_u32_saturating(scd_line.len());
    let scd_info_size = usize_to_u32_saturating(scd_info.len());
    let scd_name_size = usize_to_u32_saturating(scd_name.len());

    let exec = resolve_exec_address(summaries, text_size, data_size, bss_size)?.unwrap_or(0);
    let header = build_x_header(XHeader {
        text_size,
        data_size,
        bss_size,
        reloc_size,
        symbol_size,
        scd_line_size,
        scd_info_size,
        scd_name_size,
        exec,
    });

    let mut image = header;
    image.extend_from_slice(&text);
    image.extend_from_slice(&data);
    image.extend_from_slice(&reloc_table);
    image.extend_from_slice(&symbol_data);
    image.extend_from_slice(&scd_line);
    image.extend_from_slice(&scd_info);
    image.extend_from_slice(&scd_name);
    Ok(image)
}

pub fn apply_x_header_options(payload: &mut [u8], base_address: u32, load_mode: u8) -> Result<()> {
    if payload.len() < 64 || payload[0] != b'H' || payload[1] != b'U' {
        bail!("invalid x-format payload while applying base address");
    }
    payload[3] = load_mode;
    if base_address == 0 {
        return Ok(());
    }
    let exec_off = u32::from_be_bytes([payload[8], payload[9], payload[10], payload[11]]);
    let exec_abs = base_address.wrapping_add(exec_off);
    payload[4..8].copy_from_slice(&base_address.to_be_bytes());
    payload[8..12].copy_from_slice(&exec_abs.to_be_bytes());
    Ok(())
}

pub fn build_x_header(xh: XHeader) -> Vec<u8> {
    let mut h = vec![0u8; 64];
    h[0] = b'H';
    h[1] = b'U';
    super::put_u32_be(&mut h, 8, xh.exec);
    super::put_u32_be(&mut h, 12, xh.text_size);
    super::put_u32_be(&mut h, 16, xh.data_size);
    super::put_u32_be(&mut h, 20, xh.bss_size);
    super::put_u32_be(&mut h, 24, xh.reloc_size);
    super::put_u32_be(&mut h, 28, xh.symbol_size);
    super::put_u32_be(&mut h, 32, xh.scd_line_size);
    super::put_u32_be(&mut h, 36, xh.scd_info_size);
    super::put_u32_be(&mut h, 40, xh.scd_name_size);
    h
}

pub fn build_symbol_table(
    summaries: &[ObjectSummary],
    layout: &LayoutPlan,
    text_size: u32,
    data_size: u32,
    bss_only: u32,
    common_only: u32,
    g2lk_synth: Option<G2lkSyntheticSymbols>,
) -> Vec<u8> {
    let mut out = Vec::new();
    if let Some(synth) = g2lk_synth {
        append_symbol_entry(&mut out, 0x0202, synth.ctor_addr, CTOR_LIST_SYM);
        append_symbol_entry(&mut out, 0x0202, synth.dtor_addr, DTOR_LIST_SYM);
    }
    for (idx, summary) in summaries.iter().enumerate() {
        for sym in &summary.symbols {
            if sym.name.first() == Some(&b'*') {
                continue;
            }
            let Some((ty, addr)) = encode_symbol(
                sym,
                &layout.placements[idx].by_section,
                text_size,
                data_size,
                bss_only,
                common_only,
            ) else {
                continue;
            };

            out.extend_from_slice(&ty.to_be_bytes());
            out.extend_from_slice(&addr.to_be_bytes());
            out.extend_from_slice(&sym.name);
            out.push(0);
            if out.len() % 2 != 0 {
                out.push(0);
            }
        }
    }
    out
}

fn append_symbol_entry(out: &mut Vec<u8>, ty: u16, addr: u32, name: &[u8]) {
    out.extend_from_slice(&ty.to_be_bytes());
    out.extend_from_slice(&addr.to_be_bytes());
    out.extend_from_slice(name);
    out.push(0);
    if out.len() % 2 != 0 {
        out.push(0);
    }
}

fn encode_symbol(
    sym: &Symbol,
    placement: &BTreeMap<SectionKind, u32>,
    text_size: u32,
    data_size: u32,
    bss_only: u32,
    common_only: u32,
) -> Option<(u16, u32)> {
    match sym.section {
        SectionKind::Text => Some((
            0x0201,
            placement
                .get(&SectionKind::Text)
                .copied()
                .unwrap_or(0)
                .saturating_add(sym.value),
        )),
        SectionKind::Data => Some((
            0x0202,
            text_size
                .saturating_add(placement.get(&SectionKind::Data).copied().unwrap_or(0))
                .saturating_add(sym.value),
        )),
        SectionKind::Bss => Some((
            0x0203,
            text_size
                .saturating_add(data_size)
                .saturating_add(placement.get(&SectionKind::Bss).copied().unwrap_or(0))
                .saturating_add(sym.value),
        )),
        SectionKind::Stack => Some((
            0x0204,
            text_size
                .saturating_add(data_size)
                .saturating_add(bss_only)
                .saturating_add(common_only)
                .saturating_add(placement.get(&SectionKind::Stack).copied().unwrap_or(0))
                .saturating_add(sym.value),
        )),
        SectionKind::Common => Some((0x0003, sym.value)),
        SectionKind::Abs
        | SectionKind::RData
        | SectionKind::RBss
        | SectionKind::RStack
        | SectionKind::RLData
        | SectionKind::RLBss
        | SectionKind::RLStack => Some((0x0200, sym.value)),
        SectionKind::RCommon | SectionKind::RLCommon | SectionKind::Xref | SectionKind::Unknown(_) => None,
    }
}
