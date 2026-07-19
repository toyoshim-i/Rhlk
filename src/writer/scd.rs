use std::collections::{BTreeMap, HashMap, HashSet};
use anyhow::{bail, Context, Result};

use crate::format::obj::ObjectFile;
use crate::layout::LayoutPlan;
use crate::resolver::{ObjectSummary, SectionKind};
use super::{SectionPlacement, SectionTotals, align_even};

pub struct ScdTailView<'a> {
    pub linfo: &'a [u8],
    pub sinfo_plus_einfo: &'a [u8],
    pub ninfo: &'a [u8],
    pub sinfo_count: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct ScdXdef {
    pub section: SectionKind,
    pub value: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct CommonSymbolStats {
    pub section: SectionKind,
    pub max_size: u32,
    pub first_seen_order: usize,
    pub has_conflicting_section: bool,
}

pub fn build_scd_passthrough(
    objects: &[ObjectFile],
    summaries: &[ObjectSummary],
    layout: &LayoutPlan,
) -> Result<(Vec<u8>, Vec<u8>, Vec<u8>)> {
    let xdefs = build_scd_xdef_map(summaries);
    let mut line_table = Vec::new();
    let mut info_table = Vec::new();
    let mut name_table = Vec::new();
    let mut sinfo_pos_entries = 0u32;

    for (idx, obj) in objects.iter().enumerate() {
        let tail = &obj.scd_tail;
        let Some(view) = parse_scd_tail_view(tail) else {
            continue;
        };
        let text_pos = layout.placements[idx]
            .by_section
            .get(&SectionKind::Text)
            .copied()
            .unwrap_or(0);
        line_table.extend_from_slice(&rebase_scd_line_table(view.linfo, text_pos, sinfo_pos_entries));
        info_table.extend_from_slice(&rebase_scd_info_table(
            view.sinfo_plus_einfo,
            view.ninfo,
            view.sinfo_count,
            sinfo_pos_entries,
            &layout.placements[idx].by_section,
            layout,
            &xdefs,
        )?);
        name_table.extend_from_slice(view.ninfo);

        sinfo_pos_entries = sinfo_pos_entries.saturating_add(view.sinfo_count);
    }

    Ok((line_table, info_table, name_table))
}

pub fn parse_scd_tail_view(tail: &[u8]) -> Option<ScdTailView<'_>> {
    const SCD_HEADER_SIZE: usize = 12;
    if tail.len() < SCD_HEADER_SIZE {
        return None;
    }

    let linfo_size = u32::from_be_bytes([tail[0], tail[1], tail[2], tail[3]]) as usize;
    let sinfo_plus_einfo_size = u32::from_be_bytes([tail[4], tail[5], tail[6], tail[7]]) as usize;
    let ninfo_size = u32::from_be_bytes([tail[8], tail[9], tail[10], tail[11]]) as usize;
    let total = SCD_HEADER_SIZE
        .saturating_add(linfo_size)
        .saturating_add(sinfo_plus_einfo_size)
        .saturating_add(ninfo_size);
    if total > tail.len() {
        return None;
    }

    let linfo_start = SCD_HEADER_SIZE;
    let sinfo_start = linfo_start + linfo_size;
    let ninfo_start = sinfo_start + sinfo_plus_einfo_size;
    let linfo = &tail[linfo_start..sinfo_start];
    let sinfo_plus_einfo = &tail[sinfo_start..ninfo_start];
    let ninfo = &tail[ninfo_start..ninfo_start + ninfo_size];
    let sinfo_count = extract_sinfo_count(tail, linfo_size);
    Some(ScdTailView {
        linfo,
        sinfo_plus_einfo,
        ninfo,
        sinfo_count,
    })
}

pub fn rebase_scd_line_table(input: &[u8], text_pos: u32, sinfo_pos_entries: u32) -> Vec<u8> {
    const LINE_ENTRY_SIZE: usize = 6;
    if input.len() % LINE_ENTRY_SIZE != 0 {
        return input.to_vec();
    }
    let mut out = Vec::with_capacity(input.len());
    let mut entry_offset = 0usize;
    while entry_offset + LINE_ENTRY_SIZE <= input.len() {
        let mut loc = u32::from_be_bytes([
            input[entry_offset],
            input[entry_offset + 1],
            input[entry_offset + 2],
            input[entry_offset + 3],
        ]);
        if loc != 0 {
            loc = loc.saturating_add(text_pos);
        } else {
            loc = loc.saturating_add(sinfo_pos_entries);
        }
        out.extend_from_slice(&loc.to_be_bytes());
        out.push(input[entry_offset + 4]);
        out.push(input[entry_offset + 5]);
        entry_offset += LINE_ENTRY_SIZE;
    }
    out
}

pub fn extract_sinfo_count(tail: &[u8], linfo_size: usize) -> u32 {
    let pos = 20usize.saturating_add(linfo_size);
    if pos + 4 > tail.len() {
        return 0;
    }
    u32::from_be_bytes([tail[pos], tail[pos + 1], tail[pos + 2], tail[pos + 3]])
}

pub fn rebase_scd_info_table(
    input: &[u8],
    ninfo: &[u8],
    sinfo_count: u32,
    sinfo_pos_entries: u32,
    placement: &BTreeMap<SectionKind, u32>,
    layout: &LayoutPlan,
    xdefs: &HashMap<Vec<u8>, ScdXdef>,
) -> Result<Vec<u8>> {
    const SCD_INFO_ENTRY_SIZE: usize = 18;
    let mut out = input.to_vec();
    let sinfo_bytes = (sinfo_count as usize)
        .saturating_mul(SCD_INFO_ENTRY_SIZE)
        .min(out.len());
    rebase_sinfo_entries(&mut out, sinfo_bytes, placement, layout)?;
    rebase_einfo_entries(
        &mut out,
        sinfo_bytes,
        sinfo_pos_entries,
        ninfo,
        placement,
        layout,
        xdefs,
    )?;
    Ok(out)
}

fn rebase_sinfo_entries(
    out: &mut [u8],
    sinfo_bytes: usize,
    placement: &BTreeMap<SectionKind, u32>,
    layout: &LayoutPlan,
) -> Result<()> {
    const SCD_INFO_ENTRY_SIZE: usize = 18;
    let mut sinfo_offset = 0usize;
    while sinfo_offset + SCD_INFO_ENTRY_SIZE <= sinfo_bytes {
        let sect = u16::from_be_bytes([out[sinfo_offset + 12], out[sinfo_offset + 13]]);
        if let Some(delta) = sinfo_section_delta(sect, placement, layout)? {
            if delta != 0 {
                super::adjust_u32_at(out, sinfo_offset + 8, delta);
            }
        }
        sinfo_offset += SCD_INFO_ENTRY_SIZE;
    }
    Ok(())
}

fn rebase_einfo_entries(
    out: &mut [u8],
    sinfo_bytes: usize,
    sinfo_pos_entries: u32,
    ninfo: &[u8],
    placement: &BTreeMap<SectionKind, u32>,
    layout: &LayoutPlan,
    xdefs: &HashMap<Vec<u8>, ScdXdef>,
) -> Result<()> {
    const SCD_INFO_ENTRY_SIZE: usize = 18;
    let mut einfo_offset = sinfo_bytes;
    while einfo_offset + SCD_INFO_ENTRY_SIZE <= out.len() {
        rebase_einfo_entry(out, einfo_offset, sinfo_pos_entries, ninfo, placement, layout, xdefs)?;
        einfo_offset += SCD_INFO_ENTRY_SIZE;
    }
    Ok(())
}

fn rebase_einfo_entry(
    out: &mut [u8],
    einfo_offset: usize,
    sinfo_pos_entries: u32,
    ninfo: &[u8],
    placement: &BTreeMap<SectionKind, u32>,
    layout: &LayoutPlan,
    xdefs: &HashMap<Vec<u8>, ScdXdef>,
) -> Result<()> {
    const SCD_INFO_ENTRY_SIZE: usize = 18;
    let d6 = u32::from_be_bytes([
        out[einfo_offset],
        out[einfo_offset + 1],
        out[einfo_offset + 2],
        out[einfo_offset + 3],
    ]);
    let sect = u16::from_be_bytes([out[einfo_offset + 8], out[einfo_offset + 9]]);
    if d6 == 0 {
        let ref_idx = u32::from_be_bytes([
            out[einfo_offset + 4],
            out[einfo_offset + 5],
            out[einfo_offset + 6],
            out[einfo_offset + 7],
        ]);
        if ref_idx != 0 {
            let rebased = ref_idx.saturating_add(sinfo_pos_entries);
            out[einfo_offset + 4..einfo_offset + 8].copy_from_slice(&rebased.to_be_bytes());
        }
        return Ok(());
    }

    if matches!(sect, 0x0004 | 0x0007 | 0x000a) {
        bail!("unsupported SCD einfo section for d6!=0: {sect:#06x}");
    }
    if matches!(sect, 0x00fc..=0x00fe | 0xfffc..=0xfffe) {
        let name = decode_scd_entry_name(&out[einfo_offset..einfo_offset + SCD_INFO_ENTRY_SIZE], ninfo)
            .with_context(|| format!("invalid SCD einfo name at offset {einfo_offset}"))?;
        let (resolved_off, resolved_sect) = resolve_scd_common_reference(&name, xdefs)?;
        out[einfo_offset + 4..einfo_offset + 8].copy_from_slice(&resolved_off.to_be_bytes());
        out[einfo_offset + 8..einfo_offset + 10].copy_from_slice(&resolved_sect.to_be_bytes());
        return Ok(());
    }
    if let Some(delta) = einfo_section_delta(sect, placement, layout) {
        if delta != 0 {
            super::adjust_u32_at(out, einfo_offset + 4, delta);
        }
    }
    Ok(())
}

fn resolve_scd_common_reference(
    name: &[u8],
    xdefs: &HashMap<Vec<u8>, ScdXdef>,
) -> Result<(u32, u16)> {
    let Some(xdef) = xdefs.get(name) else {
        bail!(
            "unresolved SCD einfo common-reference for d6!=0: {}",
            String::from_utf8_lossy(name)
        );
    };
    match xdef.section {
        SectionKind::Common => Ok((xdef.value, 0x0003)),
        SectionKind::RCommon => Ok((xdef.value, 0x0006)),
        SectionKind::RLCommon => Ok((xdef.value, 0x0009)),
        _ => bail!(
            "unsupported SCD einfo common-reference target section: {:?}",
            xdef.section
        ),
    }
}

fn sinfo_section_delta(
    sect: u16,
    placement: &BTreeMap<SectionKind, u32>,
    layout: &LayoutPlan,
) -> Result<Option<i64>> {
    match sect {
        0x0001 | 0x0002 | 0x0003 | 0x0005 | 0x0006 | 0x0008 | 0x0009 => {
            Ok(einfo_section_delta(sect, placement, layout))
        }
        0x0000 | 0x00fc..=0x00fe | 0xfffc..=0xffff => Ok(None),
        _ => bail!("unsupported SCD sinfo section: {sect:#06x}"),
    }
}

fn decode_scd_entry_name(entry: &[u8], ninfo: &[u8]) -> Result<Vec<u8>> {
    if entry.len() < 8 {
        bail!("entry too short");
    }
    let head = u32::from_be_bytes([entry[0], entry[1], entry[2], entry[3]]);
    if head != 0 {
        let mut name = entry[0..8].to_vec();
        while name.last() == Some(&0) {
            name.pop();
        }
        return Ok(name);
    }
    let off = u32::from_be_bytes([entry[4], entry[5], entry[6], entry[7]]) as usize;
    if off >= ninfo.len() {
        bail!("ninfo offset out of range: {off}");
    }
    let rel_end = ninfo[off..]
        .iter()
        .position(|&b| b == 0)
        .ok_or_else(|| anyhow::anyhow!("unterminated ninfo string at offset {off}"))?;
    Ok(ninfo[off..off + rel_end].to_vec())
}

pub fn build_scd_xdef_map(summaries: &[ObjectSummary]) -> HashMap<Vec<u8>, ScdXdef> {
    let mut xdefs = HashMap::<Vec<u8>, ScdXdef>::new();
    let mut non_common = HashSet::<Vec<u8>>::new();

    for summary in summaries {
        for sym in &summary.symbols {
            if sym.name.first() == Some(&b'*') {
                continue;
            }
            if !matches!(
                sym.section,
                SectionKind::Common | SectionKind::RCommon | SectionKind::RLCommon
            ) {
                non_common.insert(sym.name.clone());
                xdefs.entry(sym.name.clone()).or_insert(ScdXdef {
                    section: sym.section,
                    value: sym.value,
                });
            }
        }
    }

    let mut common_candidates = HashMap::<Vec<u8>, CommonSymbolStats>::new();
    let mut order = 0usize;
    for summary in summaries {
        for sym in &summary.symbols {
            if !matches!(
                sym.section,
                SectionKind::Common | SectionKind::RCommon | SectionKind::RLCommon
            ) {
                continue;
            }
            let size = align_even(sym.value);
            let stats = common_candidates
                .entry(sym.name.clone())
                .or_insert(CommonSymbolStats {
                    section: sym.section,
                    max_size: size,
                    first_seen_order: order,
                    has_conflicting_section: false,
                });
            order = order.saturating_add(1);
            if stats.section != sym.section {
                stats.has_conflicting_section = true;
                continue;
            }
            if size > stats.max_size {
                stats.max_size = size;
            }
        }
    }

    let mut ordered_candidates = common_candidates.into_iter().collect::<Vec<_>>();
    ordered_candidates.sort_by_key(|(_, stats)| stats.first_seen_order);
    let mut common_offset = 0u32;
    let mut reloc_common_offset = 0u32;
    let mut reloc_long_common_offset = 0u32;
    for (name, stats) in ordered_candidates {
        if stats.has_conflicting_section || non_common.contains(&name) || xdefs.contains_key(&name) {
            continue;
        }
        let offset = match stats.section {
            SectionKind::Common => {
                let current = common_offset;
                common_offset = common_offset.saturating_add(stats.max_size);
                current
            }
            SectionKind::RCommon => {
                let current = reloc_common_offset;
                reloc_common_offset = reloc_common_offset.saturating_add(stats.max_size);
                current
            }
            SectionKind::RLCommon => {
                let current = reloc_long_common_offset;
                reloc_long_common_offset = reloc_long_common_offset.saturating_add(stats.max_size);
                current
            }
            _ => continue,
        };
        xdefs.insert(
            name,
            ScdXdef {
                section: stats.section,
                value: offset,
            },
        );
    }

    xdefs
}

pub fn einfo_section_delta(
    sect: u16,
    placement: &BTreeMap<SectionKind, u32>,
    layout: &LayoutPlan,
) -> Option<i64> {
    let totals = SectionTotals::from_layout(layout);
    let pos = SectionPlacement::new(placement);

    match sect {
        0x0001 => Some(pos.section(SectionKind::Text)),
        0x0002 => Some(pos.section(SectionKind::Data)),
        0x0003 => Some(totals.text + totals.data + pos.section(SectionKind::Bss) - totals.object_size()),
        0x0005 => Some(pos.section(SectionKind::RData)),
        0x0006 => Some(pos.section(SectionKind::RBss)),
        0x0008 => Some(pos.section(SectionKind::RLData)),
        0x0009 => Some(pos.section(SectionKind::RLBss)),
        _ => None,
    }
}
