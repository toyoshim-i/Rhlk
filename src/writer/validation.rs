use std::collections::HashMap;
use std::path::Path;
use anyhow::{bail, Result};

use crate::format::obj::{Command, ObjectFile};
use crate::layout::LayoutPlan;
use crate::resolver::{ObjectSummary, SectionKind, Symbol};
use super::{
    to_human68k_path, build_relocation_table, bss_common_stack_total, resolve_exec_address,
    build_global_symbol_addrs_with_g2lk, compute_g2lk_synthetic_symbols, section_total,
    expr, opcode, section_name, walk_commands,
};

#[derive(Default)]
pub struct CtorDtorUsage {
    seen_mask: u8,
    ctor_count: usize,
    dtor_count: usize,
    ctor_header_size: Option<u32>,
    dtor_header_size: Option<u32>,
}

impl CtorDtorUsage {
    const SEEN_CTOR: u8 = 1 << 0;
    const SEEN_DTOR: u8 = 1 << 1;
    const SEEN_DOCTOR: u8 = 1 << 2;
    const SEEN_DODTOR: u8 = 1 << 3;

    fn has_seen(&self, flag: u8) -> bool {
        self.seen_mask & flag != 0
    }

    fn set_seen(&mut self, flag: u8) {
        self.seen_mask |= flag;
    }

    fn apply_opaque_code(&mut self, code: u16) {
        match code {
            opcode::OP_CTOR_ENTRY => {
                self.set_seen(Self::SEEN_CTOR);
                self.ctor_count += 1;
            }
            opcode::OP_DTOR_ENTRY => {
                self.set_seen(Self::SEEN_DTOR);
                self.dtor_count += 1;
            }
            opcode::OP_DOCTOR => self.set_seen(Self::SEEN_DOCTOR),
            opcode::OP_DODTOR => self.set_seen(Self::SEEN_DODTOR),
            _ => {}
        }
    }

    fn set_header_size(&mut self, section: u8, size: u32) {
        match section {
            0x0c => self.ctor_header_size = Some(size),
            0x0d => self.dtor_header_size = Some(size),
            _ => {}
        }
    }

    fn push_mode_diagnostics(&self, diagnostics: &mut Vec<String>, obj_name: &str, g2lk_mode: bool, compat: bool) {
        if g2lk_mode {
            if self.has_seen(Self::SEEN_CTOR) && !self.has_seen(Self::SEEN_DOCTOR) {
                if compat {
                    diagnostics.push(format!(".doctor なしで .ctor が使われています in {obj_name}"));
                } else {
                    diagnostics.push(format!(".ctor is used without .doctor in {obj_name}"));
                }
            }
            if self.has_seen(Self::SEEN_DTOR) && !self.has_seen(Self::SEEN_DODTOR) {
                if compat {
                    diagnostics.push(format!(".dodtor なしで .dtor が使われています in {obj_name}"));
                } else {
                    diagnostics.push(format!(".dtor is used without .dodtor in {obj_name}"));
                }
            }
            return;
        }
        if self.seen_mask != 0 {
            if compat {
                diagnostics.push(format!(
                    "(do)ctor/dtor には -1 オプションの指定が必要です。 in {obj_name}"
                ));
            } else {
                diagnostics.push(format!(
                    "(do)ctor/dtor requires -1 option in {obj_name}"
                ));
            }
        }
    }

    fn push_header_size_diagnostics(&self, diagnostics: &mut Vec<String>, obj_name: &str) {
        if let Some(size) = self.ctor_header_size {
            let expected = super::usize_to_u32_saturating(self.ctor_count).saturating_mul(4);
            if size != expected {
                diagnostics.push(format!(
                    "ctor header size mismatch in {obj_name}: header={size} expected={expected}"
                ));
            }
        }
        if let Some(size) = self.dtor_header_size {
            let expected = super::usize_to_u32_saturating(self.dtor_count).saturating_mul(4);
            if size != expected {
                diagnostics.push(format!(
                    "dtor header size mismatch in {obj_name}: header={size} expected={expected}"
                ));
            }
        }
    }
}

pub fn validate_link_inputs(
    objects: &[ObjectFile],
    input_paths: &[String],
    summaries: &[ObjectSummary],
    g2lk_mode: bool,
    compat: bool,
) -> Result<()> {
    validate_unsupported_expression_commands(objects, input_paths, summaries, None, g2lk_mode, compat)
}

pub(crate) fn validate_link_inputs_with_layout(
    objects: &[ObjectFile],
    input_paths: &[String],
    summaries: &[ObjectSummary],
    layout: &LayoutPlan,
    g2lk_mode: bool,
    compat: bool,
) -> Result<()> {
    validate_unsupported_expression_commands(objects, input_paths, summaries, Some(layout), g2lk_mode, compat)
}

pub fn validate_r_convertibility(
    objects: &[ObjectFile],
    summaries: &[ObjectSummary],
    layout: &LayoutPlan,
    output_path: &str,
    g2lk_mode: bool,
    compat: bool,
) -> Result<()> {
    let text_size = section_total(layout, SectionKind::Text);
    let data_size = section_total(layout, SectionKind::Data);
    let bss_only = section_total(layout, SectionKind::Bss);
    let common_only = section_total(layout, SectionKind::Common);
    let g2lk_synth = compute_g2lk_synthetic_symbols(objects, g2lk_mode, text_size, data_size);
    let global_symbol_addrs = build_global_symbol_addrs_with_g2lk(
        summaries,
        layout,
        text_size,
        data_size,
        bss_only,
        common_only,
        g2lk_synth,
    );
    let reloc = build_relocation_table(objects, summaries, layout, text_size, &global_symbol_addrs)?;
    if !reloc.is_empty() {
        if compat {
            bail!(
                "再配置テーブルが使われています: {}",
                to_human68k_path(Path::new(output_path))
            );
        } else {
            bail!(
                "relocation table is used in {}",
                to_human68k_path(Path::new(output_path))
            );
        }
    }

    let bss_size = bss_common_stack_total(layout);
    let exec = resolve_exec_address(summaries, text_size, data_size, bss_size)?.unwrap_or(0);
    if exec != 0 {
        if compat {
            bail!(
                "実行開始アドレスがファイル先頭ではありません: {}",
                to_human68k_path(Path::new(output_path))
            );
        } else {
            bail!(
                "start address is not at the beginning of the file in {}",
                to_human68k_path(Path::new(output_path))
            );
        }
    }
    Ok(())
}

fn validate_unsupported_expression_commands(
    objects: &[ObjectFile],
    input_paths: &[String],
    summaries: &[ObjectSummary],
    layout: Option<&LayoutPlan>,
    g2lk_mode: bool,
    compat: bool,
) -> Result<()> {
    let global_symbols = collect_global_symbols(summaries);
    let global_symbol_addrs = layout.map(|plan| {
        let text_size = section_total(plan, SectionKind::Text);
        let data_size = section_total(plan, SectionKind::Data);
        let bss_only = section_total(plan, SectionKind::Bss);
        let common_only = section_total(plan, SectionKind::Common);
        let g2lk_synth = compute_g2lk_synthetic_symbols(objects, g2lk_mode, text_size, data_size);
        build_global_symbol_addrs_with_g2lk(
            summaries,
            plan,
            text_size,
            data_size,
            bss_only,
            common_only,
            g2lk_synth,
        )
    });

    let mut diagnostics = Vec::<String>::new();
    for (obj_idx, (obj, summary)) in objects.iter().zip(summaries.iter()).enumerate() {
        let reloc_ctx = layout.zip(global_symbol_addrs.as_ref()).and_then(|(plan, addrs)| {
            plan.placements
                .get(obj_idx)
                .map(|placement| (addrs, &placement.by_section))
        });
        diagnostics.extend(collect_object_expression_diagnostics(
            obj_idx,
            obj,
            summary,
            input_paths,
            &global_symbols,
            reloc_ctx,
            g2lk_mode,
            compat,
        ));
    }
    if diagnostics.is_empty() {
        return Ok(());
    }
    bail!("{}", diagnostics.join("\n"));
}

fn collect_object_expression_diagnostics(
    obj_idx: usize,
    obj: &ObjectFile,
    summary: &ObjectSummary,
    input_paths: &[String],
    global_symbols: &HashMap<Vec<u8>, Symbol>,
    reloc_ctx: Option<expr::RelocContext<'_>>,
    g2lk_mode: bool,
    compat: bool,
) -> Vec<String> {
    let obj_name = input_paths
        .get(obj_idx)
        .and_then(|p| std::path::Path::new(p).file_name())
        .and_then(|s| s.to_str())
        .map_or_else(|| format!("obj{obj_idx}.o"), std::borrow::ToOwned::to_owned);
    let mut diagnostics = Vec::<String>::new();
    let mut usage = CtorDtorUsage::default();
    walk_commands(obj, |cmd, current, local, calc_stack| match cmd {
        Command::Header { section, size, .. } => usage.set_header_size(*section, *size),
        Command::Opaque { code, .. } => {
            usage.apply_opaque_code(*code);
            let messages = expr::classify_expression_errors_with_reloc(
                *code,
                cmd,
                summary,
                global_symbols,
                current,
                calc_stack,
                reloc_ctx,
            );
            for msg in messages {
                push_expr_diagnostic(&mut diagnostics, msg, &obj_name, local, current, compat);
            }
        }
        _ => {}
    });
    usage.push_mode_diagnostics(&mut diagnostics, &obj_name, g2lk_mode, compat);
    usage.push_header_size_diagnostics(&mut diagnostics, &obj_name);
    diagnostics
}

fn collect_global_symbols(summaries: &[ObjectSummary]) -> HashMap<Vec<u8>, Symbol> {
    let mut global_symbols = HashMap::<Vec<u8>, Symbol>::new();
    for summary in summaries {
        for sym in &summary.symbols {
            global_symbols.insert(sym.name.clone(), sym.clone());
        }
    }
    global_symbols
}

fn push_expr_diagnostic(
    diagnostics: &mut Vec<String>,
    message: &str,
    obj_name: &str,
    local: u32,
    current: SectionKind,
    compat: bool,
) {
    let display_msg = if compat {
        message
    } else {
        match message {
            "計算用スタックが溢れました" => "evaluation stack overflow",
            "計算用スタックに値がありません" => "evaluation stack underflow",
            "不正な式" => "invalid expression",
            "ゼロ除算" => "division by zero",
            "バイトサイズ(-$80〜$ff)で表現できない値" => "value out of range for byte size (-$80..$ff)",
            "バイトサイズ(-$80〜$7f)で表現できない値" => "value out of range for signed byte size (-$80..$7f)",
            "ワードサイズ(-$8000〜$ffff)で表現できない値" => "value out of range for word size (-$8000..$ffff)",
            "ワードサイズ(-$8000〜$7fff)で表現できない値" => "value out of range for signed word size (-$8000..$7fff)",
            "アドレス属性シンボルの値をバイトサイズで出力" => "cannot output address attribute symbol in byte size",
            "アドレス属性シンボルの値をワードサイズで出力" => "cannot output address attribute symbol in word size",
            "32ビットディスプレースメントにアドレス属性シンボルの値を出力" => "cannot output address attribute symbol in 32-bit displacement",
            other => other,
        }
    };
    diagnostics.push(format!(
        "{display_msg} in {obj_name}\n at {local:08x} ({})",
        section_name(current)
    ));
}
