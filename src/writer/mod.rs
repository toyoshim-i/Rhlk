use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use anyhow::{bail, Context, Result};

use crate::format::obj::{Command, ObjectFile};
use crate::layout::LayoutPlan;
use crate::resolver::{ObjectSummary, SectionKind};

mod map;
pub use map::write_map;
#[cfg(test)]
pub(crate) use map::{MapSizes, build_map_text};

mod ctor_dtor;
mod opcode;
mod expr;

mod options;
pub use options::{BssPolicy, OutputFormat, OutputOptions, RelocationCheck, SymbolTablePolicy, WriterError};
pub(crate) use options::{ExprEntry, GlobalSymbolAddr};

mod validation;
pub use validation::{validate_link_inputs, validate_r_convertibility};

mod x_image;
pub use x_image::{apply_x_header_options, build_x_image_with_options, build_x_header, XHeader};

mod r_payload;
pub use r_payload::{build_r_payload, patch_mcs_size};

mod scd;
pub use scd::{build_scd_passthrough, build_scd_xdef_map};

mod section_info;
pub use section_info::patch_section_size_info;

pub(crate) const CTOR_LIST_SYM: &[u8] = b"___CTOR_LIST__";
pub(crate) const DTOR_LIST_SYM: &[u8] = b"___DTOR_LIST__";

/// Writes a linked output image to `output_path`.
///
/// # Errors
/// Returns an error when validation, image generation, header patching, or file write fails.
pub fn write_output(
    output_path: &str,
    options: OutputOptions,
    objects: &[ObjectFile],
    input_paths: &[String],
    summaries: &[ObjectSummary],
    layout: &LayoutPlan,
) -> Result<()> {
    validation::validate_link_inputs_with_layout(
        objects,
        input_paths,
        summaries,
        layout,
        options.g2lk_mode,
        options.compat,
    )?;

    if matches!(options.format, OutputFormat::R | OutputFormat::Mcs)
        && matches!(options.relocation_check, RelocationCheck::Strict)
    {
        validate_r_convertibility(objects, summaries, layout, output_path, options.g2lk_mode, options.compat)?;
    }

    let mut payload = if matches!(options.format, OutputFormat::R | OutputFormat::Mcs) {
        build_r_payload(
            objects,
            summaries,
            layout,
            matches!(options.bss_policy, BssPolicy::Omit),
            options.g2lk_mode,
        )?
    } else {
        build_x_image_with_options(
            objects,
            summaries,
            layout,
            matches!(options.symbol_table, SymbolTablePolicy::Keep),
            options.g2lk_mode,
        )
        .map_err(|err| {
            if err
                .downcast_ref::<WriterError>()
                .is_some_and(|e| matches!(e, WriterError::RelocationTargetAddressIsOdd { .. }))
            {
                if options.compat {
                    anyhow::anyhow!(
                        "再配置対象が奇数アドレスにあります: {}",
                        to_human68k_path(Path::new(output_path))
                    )
                } else {
                    anyhow::anyhow!(
                        "relocation target address is odd in {}",
                        to_human68k_path(Path::new(output_path))
                    )
                }
            } else {
                err
            }
        })?
    };

    if matches!(options.format, OutputFormat::X) && (options.base_address != 0 || options.load_mode != 0) {
        apply_x_header_options(&mut payload, options.base_address, options.load_mode)?;
    }
    if options.section_info {
        patch_section_size_info(
            &mut payload,
            matches!(options.format, OutputFormat::R | OutputFormat::Mcs),
            summaries,
            layout,
        )?;
    }

    if matches!(options.format, OutputFormat::Mcs) {
        let bss_extra = if matches!(options.bss_policy, BssPolicy::Omit) {
            0
        } else {
            bss_common_stack_total(layout)
        };
        patch_mcs_size(&mut payload, bss_extra).map_err(|_| {
            if options.compat {
                anyhow::anyhow!(
                    "MACS形式ファイルではありません: {}",
                    to_human68k_path(Path::new(output_path))
                )
            } else {
                anyhow::anyhow!(
                    "not a MACS format file: {}",
                    to_human68k_path(Path::new(output_path))
                )
            }
        })?;
    }
    std::fs::write(output_path, payload).with_context(|| format!("failed to write {output_path}"))?;
    Ok(())
}

pub(crate) fn section_total(layout: &LayoutPlan, section: SectionKind) -> u32 {
    layout.total_size_by_section.get(&section).copied().unwrap_or(0)
}

pub(crate) fn bss_common_stack_total(layout: &LayoutPlan) -> u32 {
    section_total(layout, SectionKind::Bss)
        .saturating_add(section_total(layout, SectionKind::Common))
        .saturating_add(section_total(layout, SectionKind::Stack))
}

pub(crate) fn section_tag(section: SectionKind) -> &'static str {
    match section {
        SectionKind::Abs => "abs",
        SectionKind::Text => "text",
        SectionKind::Data => "data",
        SectionKind::Bss => "bss",
        SectionKind::Stack => "stack",
        SectionKind::RData => "rdata",
        SectionKind::RBss => "rbss",
        SectionKind::RStack => "rstack",
        SectionKind::RLData => "rldata",
        SectionKind::RLBss => "rlbss",
        SectionKind::RLStack => "rlstack",
        SectionKind::Common => "common",
        SectionKind::RCommon => "rcommon",
        SectionKind::RLCommon => "rlcommon",
        SectionKind::Xref => "xref",
        SectionKind::Unknown(_) => "unknown",
    }
}

pub(crate) fn link_initialized_sections(
    objects: &[ObjectFile],
    summaries: &[ObjectSummary],
    layout: &LayoutPlan,
    section_order: &[SectionKind],
) -> Result<BTreeMap<SectionKind, Vec<u8>>> {
    if objects.len() != summaries.len() || objects.len() != layout.placements.len() {
        bail!("internal mismatch: objects/summaries/layout length differs");
    }

    let mut linked = BTreeMap::<SectionKind, Vec<u8>>::new();
    for &section in section_order {
        let total = usize::try_from(section_total(layout, section)).unwrap_or(usize::MAX);
        linked.insert(section, vec![0; total]);
    }

    for idx in 0..objects.len() {
        let obj_bytes = build_object_initialized_sections(&objects[idx], &summaries[idx]);
        for (section, bytes) in obj_bytes {
            let Some(start) = layout.placements[idx].by_section.get(&section).copied() else {
                continue;
            };
            if bytes.is_empty() {
                continue;
            }

            let target = linked
                .get_mut(&section)
                .with_context(|| format!("missing target section buffer: {section:?}"))?;
            let begin = start as usize;
            let end = begin + bytes.len();
            if end > target.len() {
                bail!("section overflow while placing object {idx} in {section:?}");
            }
            target[begin..end].copy_from_slice(&bytes);
        }
    }

    Ok(linked)
}

fn build_object_initialized_sections(
    object: &ObjectFile,
    summary: &ObjectSummary,
) -> BTreeMap<SectionKind, Vec<u8>> {
    let mut by_section = BTreeMap::<SectionKind, Vec<u8>>::new();

    walk_commands(object, |cmd, current, local, _calc_stack| {
        if !is_initialized_section(current) {
            return;
        }
        match cmd {
            Command::RawData(data) => {
                let begin = u32_to_usize_saturating(local);
                let end = begin.saturating_add(data.len());
                let entry = by_section.entry(current).or_default();
                if entry.len() < end {
                    entry.resize(end, 0);
                }
                entry[begin..end].copy_from_slice(data);
            }
            Command::DefineSpace { size } => {
                let end = u32_to_usize_saturating(local.saturating_add(*size));
                let entry = by_section.entry(current).or_default();
                if entry.len() < end {
                    entry.resize(end, 0);
                }
            }
            Command::Opaque { code, .. } => {
                let write_size = usize::from(opaque_write_size(*code));
                if write_size == 0 {
                    return;
                }
                let begin = u32_to_usize_saturating(local);
                let end = begin.saturating_add(write_size);
                let entry = by_section.entry(current).or_default();
                if entry.len() < end {
                    entry.resize(end, 0);
                }
            }
            Command::Header { .. }
            | Command::ChangeSection { .. }
            | Command::DefineSymbol { .. }
            | Command::Request { .. }
            | Command::StartAddress { .. }
            | Command::SourceFile { .. }
            | Command::End => {}
        }
    });

    for section in [SectionKind::Text, SectionKind::Data, SectionKind::RData, SectionKind::RLData] {
        let expected = section_size(summary, section) as usize;
        let entry = by_section.entry(section).or_default();
        if entry.len() < expected {
            entry.resize(expected, 0);
        } else if entry.len() > expected {
            entry.truncate(expected);
        }
    }

    by_section
}

pub(crate) fn is_initialized_section(section: SectionKind) -> bool {
    matches!(
        section,
        SectionKind::Text | SectionKind::Data | SectionKind::RData | SectionKind::RLData
    )
}

fn section_size(summary: &ObjectSummary, section: SectionKind) -> u32 {
    let declared = summary
        .declared_section_sizes
        .get(&section)
        .copied()
        .unwrap_or(0);
    let observed = summary
        .observed_section_usage
        .get(&section)
        .copied()
        .unwrap_or(0);
    align_even(declared.max(observed))
}

pub(crate) fn align_even(v: u32) -> u32 {
    (v + 1) & !1
}

pub(crate) fn build_relocation_table(
    objects: &[ObjectFile],
    summaries: &[ObjectSummary],
    layout: &LayoutPlan,
    total_text_size: u32,
    global_symbol_addrs: &HashMap<Vec<u8>, GlobalSymbolAddr>,
) -> Result<Vec<u8>> {
    let mut offsets = Vec::<u32>::new();
    for (idx, (obj, summary)) in objects.iter().zip(summaries.iter()).enumerate() {
        collect_object_relocations(
            obj,
            summary,
            &layout.placements[idx].by_section,
            total_text_size,
            global_symbol_addrs,
            &mut offsets,
        );
    }
    if let Some(odd) = offsets.iter().copied().find(|off| off & 1 != 0) {
        bail!(WriterError::RelocationTargetAddressIsOdd { offset: odd });
    }
    offsets.sort_unstable();
    offsets.dedup();
    Ok(encode_relocation_offsets(&offsets))
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct G2lkSyntheticSymbols {
    pub(crate) ctor_addr: u32,
    pub(crate) dtor_addr: u32,
    pub(crate) data_growth: u32,
}

pub(crate) fn compute_g2lk_synthetic_symbols(
    objects: &[ObjectFile],
    g2lk_mode: bool,
    text_size: u32,
    data_size: u32,
) -> Option<G2lkSyntheticSymbols> {
    if !g2lk_mode {
        return None;
    }
    let mut doctor = false;
    let mut has_dodtor = false;
    let mut ctor_count = 0u32;
    let mut dtor_count = 0u32;
    for obj in objects {
        walk_commands(obj, |cmd, _current, _local, _calc_stack| {
            let Command::Opaque { code, .. } = cmd else {
                return;
            };
            match *code {
                opcode::OP_DOCTOR => doctor = true,
                opcode::OP_DODTOR => has_dodtor = true,
                opcode::OP_CTOR_ENTRY => ctor_count = ctor_count.saturating_add(1),
                opcode::OP_DTOR_ENTRY => dtor_count = dtor_count.saturating_add(1),
                _ => {}
            }
        });
    }
    let ctor_size = if doctor {
        8u32.saturating_add(ctor_count.saturating_mul(4))
    } else {
        0
    };
    let dtor_size = if has_dodtor {
        8u32.saturating_add(dtor_count.saturating_mul(4))
    } else {
        0
    };
    let ctor_addr = text_size.saturating_add(data_size);
    let dtor_addr = ctor_addr.saturating_add(ctor_size);
    Some(G2lkSyntheticSymbols {
        ctor_addr,
        dtor_addr,
        data_growth: ctor_size.saturating_add(dtor_size),
    })
}

fn inject_g2lk_symbols(
    global_symbol_addrs: &mut HashMap<Vec<u8>, GlobalSymbolAddr>,
    g2lk_synth: Option<G2lkSyntheticSymbols>,
) {
    let Some(synth) = g2lk_synth else {
        return;
    };
    global_symbol_addrs.insert(
        CTOR_LIST_SYM.to_vec(),
        GlobalSymbolAddr {
            section: SectionKind::Data,
            addr: synth.ctor_addr,
        },
    );
    global_symbol_addrs.insert(
        DTOR_LIST_SYM.to_vec(),
        GlobalSymbolAddr {
            section: SectionKind::Data,
            addr: synth.dtor_addr,
        },
    );
}

pub(crate) fn build_global_symbol_addrs_with_g2lk(
    summaries: &[ObjectSummary],
    layout: &LayoutPlan,
    text_size: u32,
    data_size: u32,
    bss_only: u32,
    common_only: u32,
    g2lk_synth: Option<G2lkSyntheticSymbols>,
) -> HashMap<Vec<u8>, GlobalSymbolAddr> {
    let mut global_symbol_addrs =
        build_global_symbol_addrs(summaries, layout, text_size, data_size, bss_only, common_only);
    inject_g2lk_symbols(&mut global_symbol_addrs, g2lk_synth);
    global_symbol_addrs
}

pub(crate) fn extend_data_for_g2lk(
    linked: &mut BTreeMap<SectionKind, Vec<u8>>,
    objects: &[ObjectFile],
    g2lk_mode: bool,
    text_size: u32,
    data_size: u32,
) -> (u32, Option<G2lkSyntheticSymbols>) {
    let g2lk_synth = compute_g2lk_synthetic_symbols(objects, g2lk_mode, text_size, data_size);
    let mut updated_data_size = data_size;
    if let Some(synth) = g2lk_synth {
        if synth.data_growth != 0 {
            let data = linked.entry(SectionKind::Data).or_default();
            let new_size = data_size.saturating_add(synth.data_growth);
            data.resize(usize::try_from(new_size).unwrap_or(usize::MAX), 0);
            updated_data_size = new_size;
        }
    }
    (updated_data_size, g2lk_synth)
}

pub(crate) fn to_human68k_path(path: &Path) -> String {
    format!("A:{}", path.to_string_lossy().replace('/', "\\"))
}

fn collect_object_relocations(
    object: &ObjectFile,
    summary: &ObjectSummary,
    placement: &BTreeMap<SectionKind, u32>,
    total_text_size: u32,
    global_symbol_addrs: &HashMap<Vec<u8>, GlobalSymbolAddr>,
    out: &mut Vec<u32>,
) {
    walk_commands(object, |cmd, current, local, _calc_stack| {
        let Command::Opaque { code, payload } = cmd else {
            return;
        };
        if opaque_write_size(*code) == 0 {
            return;
        }
        if !matches!(current, SectionKind::Text | SectionKind::Data) {
            return;
        }
        if !should_relocate(*code, payload, summary, global_symbol_addrs) {
            return;
        }
        let section_base = match current {
            SectionKind::Data => total_text_size,
            _ => 0,
        };
        let placed = placement.get(&current).copied().unwrap_or(0);
        out.push(section_base.saturating_add(placed).saturating_add(local));
    });
}

fn opaque_write_size(code: u16) -> u8 {
    let hi = code_hi(code);
    match hi {
        opcode::OPH_ABS_WORD
        | opcode::OPH_ADD_WORD
        | opcode::OPH_WRT_STK_BYTE
        | opcode::OPH_ABS_WORD_ALT
        | opcode::OPH_XREF_WORD
        | opcode::OPH_ADD_WORD_ALT
        | opcode::OPH_ADD_XREF_WORD
        | opcode::OPH_DISP_WORD
        | opcode::OPH_DISP_WORD_ALIAS
        | opcode::OPH_WRT_STK_WORD_TEXT
        | opcode::OPH_WRT_STK_WORD_RELOC => 2,
        opcode::OPH_ABS_BYTE
        | opcode::OPH_ADD_BYTE
        | opcode::OPH_ADD_XREF_BYTE
        | opcode::OPH_DISP_BYTE
        | opcode::OPH_WRT_STK_BYTE_RAW => 1,
        opcode::OPH_ABS_LONG
        | opcode::OPH_XREF_LONG
        | opcode::OPH_ADD_LONG
        | opcode::OPH_ADD_XREF_LONG
        | opcode::OPH_DISP_LONG
        | opcode::OPH_WRT_STK_LONG
        | opcode::OPH_WRT_STK_LONG_ALT
        | opcode::OPH_WRT_STK_LONG_RELOC => 4,
        _ => 0,
    }
}

fn needs_relocation(code: u16) -> bool {
    matches!(
        code_hi(code),
        opcode::OPH_ABS_LONG
            | opcode::OPH_XREF_LONG
            | opcode::OPH_ADD_LONG
            | opcode::OPH_ADD_XREF_LONG
            | opcode::OPH_DISP_LONG
    )
}

pub(crate) fn walk_commands<F>(obj: &ObjectFile, mut on_command: F)
where
    F: FnMut(&Command, SectionKind, u32, &mut Vec<ExprEntry>),
{
    let mut current = SectionKind::Text;
    let mut cursor_by_section = BTreeMap::<SectionKind, u32>::new();
    let mut calc_stack = Vec::<ExprEntry>::new();
    for cmd in &obj.commands {
        let local = cursor_by_section.get(&current).copied().unwrap_or(0);
        on_command(cmd, current, local, &mut calc_stack);
        match cmd {
            Command::ChangeSection { section } => {
                current = SectionKind::from_u8(*section);
            }
            Command::RawData(bytes) => {
                bump_cursor(
                    &mut cursor_by_section,
                    current,
                    usize_to_u32_saturating(bytes.len()),
                );
            }
            Command::DefineSpace { size } => {
                bump_cursor(&mut cursor_by_section, current, *size);
            }
            Command::Opaque { code, .. } => {
                bump_cursor(
                    &mut cursor_by_section,
                    current,
                    u32::from(opaque_write_size(*code)),
                );
            }
            _ => {}
        }
    }
}

pub(crate) fn build_global_symbol_addrs(
    summaries: &[ObjectSummary],
    layout: &LayoutPlan,
    text_size: u32,
    data_size: u32,
    bss_only: u32,
    common_only: u32,
) -> HashMap<Vec<u8>, GlobalSymbolAddr> {
    let mut map = HashMap::new();
    for (idx, summary) in summaries.iter().enumerate() {
        let placement = &layout.placements[idx].by_section;
        for sym in &summary.symbols {
            let addr = match sym.section {
                SectionKind::Text => placement
                    .get(&SectionKind::Text)
                    .copied()
                    .unwrap_or(0)
                    .saturating_add(sym.value),
                SectionKind::Data => text_size
                    .saturating_add(placement.get(&SectionKind::Data).copied().unwrap_or(0))
                    .saturating_add(sym.value),
                SectionKind::Bss => text_size
                    .saturating_add(data_size)
                    .saturating_add(placement.get(&SectionKind::Bss).copied().unwrap_or(0))
                    .saturating_add(sym.value),
                SectionKind::Stack => text_size
                    .saturating_add(data_size)
                    .saturating_add(bss_only)
                    .saturating_add(common_only)
                    .saturating_add(placement.get(&SectionKind::Stack).copied().unwrap_or(0))
                    .saturating_add(sym.value),
                SectionKind::Common => text_size
                    .saturating_add(data_size)
                    .saturating_add(bss_only)
                    .saturating_add(sym.value),
                _ => sym.value,
            };
            map.insert(
                sym.name.clone(),
                GlobalSymbolAddr {
                    section: sym.section,
                    addr,
                },
            );
        }
    }
    map
}

pub(crate) fn patch_opaque_commands(
    linked: &mut BTreeMap<SectionKind, Vec<u8>>,
    objects: &[ObjectFile],
    summaries: &[ObjectSummary],
    layout: &LayoutPlan,
    global_symbol_addrs: &HashMap<Vec<u8>, GlobalSymbolAddr>,
) {
    for (idx, (obj, summary)) in objects.iter().zip(summaries.iter()).enumerate() {
        walk_commands(obj, |cmd, current, local, calc_stack| {
            let Command::Opaque { code, payload } = cmd else {
                return;
            };
            let [hi, lo] = code.to_be_bytes();
            if hi == opcode::OPH_PUSH_VALUE_BASE {
                if let Some(entry) = evaluate_push_80_for_patch(
                    lo,
                    payload,
                    summary,
                    global_symbol_addrs,
                    &layout.placements[idx].by_section,
                ) {
                    calc_stack.push(entry);
                }
            } else if hi == opcode::OPH_EXPR_BASE {
                let _ = expr::evaluate_a0(lo, calc_stack);
            }
            if let Some(bytes) =
                materialize_stack_write_opaque(*code, calc_stack).or_else(|| {
                    materialize_opaque(
                        *code,
                        payload,
                        summary,
                        global_symbol_addrs,
                        &layout.placements[idx].by_section,
                    )
                })
                .and_then(|v| if is_initialized_section(current) { Some(v) } else { None })
            {
                let Some(start) = layout.placements[idx].by_section.get(&current).copied() else {
                    return;
                };
                let Some(target) = linked.get_mut(&current) else {
                    return;
                };
                let begin = (start.saturating_add(local)) as usize;
                let end = begin.saturating_add(bytes.len());
                if end <= target.len() {
                    target[begin..end].copy_from_slice(&bytes);
                }
            }
        });
    }
}

fn materialize_stack_write_opaque(code: u16, calc_stack: &mut Vec<ExprEntry>) -> Option<Vec<u8>> {
    let hi = code_hi(code);
    let v = match hi {
        opcode::OPH_WRT_STK_BYTE
        | opcode::OPH_WRT_STK_WORD_TEXT
        | opcode::OPH_WRT_STK_LONG
        | opcode::OPH_WRT_STK_BYTE_RAW
        | opcode::OPH_WRT_STK_LONG_ALT
        | opcode::OPH_WRT_STK_WORD_RELOC
        | opcode::OPH_WRT_STK_LONG_RELOC => calc_stack.pop()?,
        _ => return None,
    };
    let out = match hi {
        opcode::OPH_WRT_STK_BYTE => vec![0x00, i32_low_u8(v.value)],
        opcode::OPH_WRT_STK_BYTE_RAW => vec![i32_low_u8(v.value)],
        opcode::OPH_WRT_STK_WORD_TEXT | opcode::OPH_WRT_STK_WORD_RELOC => {
            i32_low_u16(v.value).to_be_bytes().to_vec()
        }
        opcode::OPH_WRT_STK_LONG | opcode::OPH_WRT_STK_LONG_ALT | opcode::OPH_WRT_STK_LONG_RELOC => {
            i32_bits_to_u32(v.value).to_be_bytes().to_vec()
        }
        _ => return None,
    };
    Some(out)
}

fn evaluate_push_80_for_patch(
    lo: u8,
    payload: &[u8],
    summary: &ObjectSummary,
    global_symbol_addrs: &HashMap<Vec<u8>, GlobalSymbolAddr>,
    placement: &BTreeMap<SectionKind, u32>,
) -> Option<ExprEntry> {
    if is_common_or_xref_section(lo) {
        let label_no = read_u16_be(payload)?;
        let xref = summary.xrefs.iter().find(|x| x.value == u32::from(label_no))?;
        let sym = global_symbol_addrs.get(&xref.name)?;
        let stat = match expr::section_stat(sym.section) {
            0 => 0,
            1 => 1,
            _ => 2,
        };
        return Some(ExprEntry {
            stat,
            value: u32_bits_to_i32(sym.addr),
        });
    }
    if reloc_section_kind(lo).is_some() {
        let raw_value = read_i32_be(payload)?;
        let value = section_value_with_placement(lo, raw_value, placement)?;
        let stat = match lo {
            0x01..=0x04 => 1,
            _ => 2,
        };
        return Some(ExprEntry { stat, value });
    }
    if is_abs_section(lo) {
        let value = read_i32_be(payload)?;
        return Some(ExprEntry { stat: 0, value });
    }
    None
}

fn materialize_opaque(
    code: u16,
    payload: &[u8],
    summary: &ObjectSummary,
    global_symbol_addrs: &HashMap<Vec<u8>, GlobalSymbolAddr>,
    placement: &BTreeMap<SectionKind, u32>,
) -> Option<Vec<u8>> {
    let hi = code_hi(code);
    let value = resolve_opaque_value(code, payload, summary, global_symbol_addrs, placement)?;
    match hi {
        opcode::OPH_ABS_WORD | opcode::OPH_ADD_WORD => Some(vec![0x00, i32_low_u8(value)]),
        opcode::OPH_ABS_BYTE
        | opcode::OPH_XREF_BYTE
        | opcode::OPH_ADD_BYTE
        | opcode::OPH_ADD_XREF_BYTE
        | opcode::OPH_DISP_BYTE => Some(vec![i32_low_u8(value)]),
        opcode::OPH_ABS_WORD_ALT
        | opcode::OPH_XREF_WORD
        | opcode::OPH_ADD_WORD_ALT
        | opcode::OPH_ADD_XREF_WORD
        | opcode::OPH_DISP_WORD
        | opcode::OPH_DISP_WORD_ALIAS => Some(i32_low_u16(value).to_be_bytes().to_vec()),
        opcode::OPH_ABS_LONG
        | opcode::OPH_XREF_LONG
        | opcode::OPH_ADD_LONG
        | opcode::OPH_ADD_XREF_LONG
        | opcode::OPH_DISP_LONG => Some(i32_bits_to_u32(value).to_be_bytes().to_vec()),
        _ => None,
    }
}

fn resolve_opaque_value(
    code: u16,
    payload: &[u8],
    summary: &ObjectSummary,
    global_symbol_addrs: &HashMap<Vec<u8>, GlobalSymbolAddr>,
    placement: &BTreeMap<SectionKind, u32>,
) -> Option<i32> {
    let hi = code_hi(code);
    let lo = code_lo(code);

    if matches!(
        hi,
        opcode::OPH_DISP_WORD
            | opcode::OPH_DISP_WORD_ALIAS
            | opcode::OPH_DISP_LONG
            | opcode::OPH_DISP_BYTE
    ) {
        let adr = read_i32_be(payload)?;
        let label_no = read_u16_be(payload.get(4..)?)?;
        let xref = summary.xrefs.iter().find(|x| x.value == u32::from(label_no))?;
        let sym = global_symbol_addrs.get(&xref.name)?;
        let base = section_value_with_placement(lo, adr, placement)?;
        return Some(u32_bits_to_i32(sym.addr).wrapping_sub(base));
    }

    let mut base = if is_common_or_xref_section(lo) {
        let label_no = read_u16_be(payload)?;
        let xref = summary.xrefs.iter().find(|x| x.value == u32::from(label_no))?;
        global_symbol_addrs
            .get(&xref.name)
            .map(|v| u32_bits_to_i32(v.addr))?
    } else if reloc_section_kind(lo).is_some() {
        let v = read_i32_be(payload)?;
        section_value_with_placement(lo, v, placement)?
    } else if is_abs_section(lo) {
        read_i32_be(payload)?
    } else {
        return None;
    };

    if matches!(
        hi,
        opcode::OPH_ADD_WORD
            | opcode::OPH_ADD_WORD_ALT
            | opcode::OPH_ADD_LONG
            | opcode::OPH_ADD_BYTE
            | opcode::OPH_ADD_XREF_WORD
            | opcode::OPH_ADD_XREF_LONG
            | opcode::OPH_ADD_XREF_BYTE
    ) {
        let off_pos = if is_common_or_xref_section(lo) { 2 } else { 4 };
        let off = read_i32_be(payload.get(off_pos..)?)?;
        base = base.wrapping_add(off);
    }

    Some(base)
}

fn section_value_with_placement(lo: u8, value: i32, placement: &BTreeMap<SectionKind, u32>) -> Option<i32> {
    let sect = reloc_section_kind(lo)?;
    let base = u32_bits_to_i32(placement.get(&sect).copied().unwrap_or(0));
    Some(base.wrapping_add(value))
}

fn should_relocate(
    code: u16,
    payload: &[u8],
    summary: &ObjectSummary,
    global_symbol_addrs: &HashMap<Vec<u8>, GlobalSymbolAddr>,
) -> bool {
    if !needs_relocation(code) {
        return false;
    }
    let lo = code_lo(code);
    if is_reloc_section(lo) {
        return true;
    }
    if is_xref_section(lo) {
        let Some(label_no) = read_u16_be(payload) else {
            return false;
        };
        let Some(xref) = summary.xrefs.iter().find(|x| x.value == u32::from(label_no)) else {
            return false;
        };
        let Some(sym) = global_symbol_addrs.get(&xref.name) else {
            return false;
        };
        return matches!(
            sym.section,
            SectionKind::Text | SectionKind::Data | SectionKind::Bss | SectionKind::Stack | SectionKind::Common
        );
    }
    false
}

fn is_reloc_section(sect: u8) -> bool {
    reloc_section_kind(sect).is_some()
}

pub(super) fn reloc_section_kind(section: u8) -> Option<SectionKind> {
    let kind = SectionKind::from_u8(section);
    match kind {
        SectionKind::Text
        | SectionKind::Data
        | SectionKind::Bss
        | SectionKind::Stack
        | SectionKind::RData
        | SectionKind::RBss
        | SectionKind::RStack
        | SectionKind::RLData
        | SectionKind::RLBss
        | SectionKind::RLStack => Some(kind),
        _ => None,
    }
}

pub(super) fn is_common_or_xref_section(section: u8) -> bool {
    matches!(
        SectionKind::from_u8(section),
        SectionKind::RLCommon | SectionKind::RCommon | SectionKind::Common | SectionKind::Xref
    )
}

pub(super) fn is_xref_section(section: u8) -> bool {
    matches!(SectionKind::from_u8(section), SectionKind::Xref)
}

pub(super) fn is_abs_section(section: u8) -> bool {
    matches!(SectionKind::from_u8(section), SectionKind::Abs)
}

fn bump_cursor(map: &mut BTreeMap<SectionKind, u32>, section: SectionKind, add: u32) {
    let entry = map.entry(section).or_insert(0);
    *entry = entry.saturating_add(add);
}

fn encode_relocation_offsets(offsets: &[u32]) -> Vec<u8> {
    let mut out = Vec::new();
    for &off in offsets {
        if off < 0x10000 && off != 1 {
            let short = u16::try_from(off).expect("off < 0x10000");
            out.extend_from_slice(&short.to_be_bytes());
        } else {
            out.extend_from_slice(&1u16.to_be_bytes());
            out.extend_from_slice(&off.to_be_bytes());
        }
    }
    out
}

fn code_hi(code: u16) -> u8 {
    code.to_be_bytes()[0]
}

fn code_lo(code: u16) -> u8 {
    code.to_be_bytes()[1]
}

fn i32_low_u8(value: i32) -> u8 {
    value.to_be_bytes()[3]
}

fn i32_low_u16(value: i32) -> u16 {
    let b = value.to_be_bytes();
    u16::from_be_bytes([b[2], b[3]])
}

fn i32_bits_to_u32(value: i32) -> u32 {
    u32::from_be_bytes(value.to_be_bytes())
}

fn u32_bits_to_i32(value: u32) -> i32 {
    i32::from_be_bytes(value.to_be_bytes())
}

pub(crate) fn usize_to_u32_saturating(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

fn u32_to_usize_saturating(value: u32) -> usize {
    usize::try_from(value).unwrap_or(usize::MAX)
}

pub(crate) fn resolve_exec_address(
    summaries: &[ObjectSummary],
    text_size: u32,
    data_size: u32,
    _bss_size: u32,
) -> Result<Option<u32>> {
    let starts = summaries
        .iter()
        .filter_map(|s| s.start_address)
        .collect::<Vec<_>>();
    if starts.len() > 1 {
        bail!("multiple start addresses are specified");
    }
    let Some(start) = starts.first().copied() else {
        return Ok(None);
    };
    let (sect, addr) = start;
    let base = match sect {
        0x02 => text_size,
        0x03 => text_size.saturating_add(data_size),
        _ => 0,
    };
    Ok(Some(base.saturating_add(addr)))
}

pub(crate) fn adjust_u32_at(bytes: &mut [u8], offset: usize, delta: i64) {
    let base = u32::from_be_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ]);
    let adjusted = base.wrapping_add(i64_low_u32(delta));
    bytes[offset..offset + 4].copy_from_slice(&adjusted.to_be_bytes());
}

fn i64_low_u32(value: i64) -> u32 {
    let bytes = value.to_be_bytes();
    u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]])
}

pub(crate) fn read_u16_be(bytes: &[u8]) -> Option<u16> {
    if bytes.len() < 2 {
        return None;
    }
    Some(u16::from_be_bytes([bytes[0], bytes[1]]))
}

fn read_i32_be(bytes: &[u8]) -> Option<i32> {
    if bytes.len() < 4 {
        return None;
    }
    Some(i32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

pub(crate) fn read_u32_be(bytes: &[u8]) -> Option<u32> {
    if bytes.len() < 4 {
        return None;
    }
    Some(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

pub(crate) fn section_name(section: SectionKind) -> &'static str {
    match section {
        SectionKind::Text => "text",
        SectionKind::Data => "data",
        SectionKind::Bss => "bss",
        SectionKind::Stack => "stack",
        SectionKind::RData => "rdata",
        SectionKind::RBss => "rbss",
        SectionKind::RStack => "rstack",
        SectionKind::RLData => "rldata",
        SectionKind::RLBss => "rlbss",
        SectionKind::RLStack => "rlstack",
        _ => "abs",
    }
}

pub(crate) fn put_u32_be(buf: &mut [u8], at: usize, v: u32) {
    let b = v.to_be_bytes();
    buf[at..at + 4].copy_from_slice(&b);
}

pub(crate) struct SectionTotals {
    pub(crate) text: i64,
    pub(crate) data: i64,
    pub(crate) bss: i64,
    pub(crate) common: i64,
    pub(crate) stack: i64,
}

impl SectionTotals {
    pub(crate) fn from_layout(layout: &LayoutPlan) -> Self {
        Self {
            text: i64::from(section_total(layout, SectionKind::Text)),
            data: i64::from(section_total(layout, SectionKind::Data)),
            bss: i64::from(section_total(layout, SectionKind::Bss)),
            common: i64::from(section_total(layout, SectionKind::Common)),
            stack: i64::from(section_total(layout, SectionKind::Stack)),
        }
    }

    pub(crate) fn object_size(self) -> i64 {
        self.text + self.data + self.bss + self.common + self.stack
    }
}

pub(crate) struct SectionPlacement<'a> {
    pub(crate) placement: &'a BTreeMap<SectionKind, u32>,
}

impl SectionPlacement<'_> {
    pub(crate) fn new(placement: &BTreeMap<SectionKind, u32>) -> SectionPlacement<'_> {
        SectionPlacement { placement }
    }

    pub(crate) fn section(&self, section: SectionKind) -> i64 {
        i64::from(self.placement.get(&section).copied().unwrap_or(0))
    }
}

#[cfg(test)]
pub(crate) fn build_x_image(
    objects: &[ObjectFile],
    summaries: &[ObjectSummary],
    layout: &LayoutPlan,
) -> Result<Vec<u8>> {
    build_x_image_with_options(objects, summaries, layout, true, false)
}

#[cfg(test)]
mod tests;
