use std::env;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::cli::{Args, BssMode, G2lkMode, OutputRequest, RelocationCheckMode, RuntimeConfig, SymbolMode};
use crate::format::obj::{Command, ObjectFile};
use crate::layout::{plan_layout, LayoutPlan};
use crate::resolver::{resolve_object, ObjectSummary, SectionKind};
use crate::writer::{BssPolicy, OutputFormat, OutputOptions, RelocationCheck, SymbolTablePolicy, write_map, write_output};

use super::{
    expand_inputs, load_objects_with_requests_paths, inject_define_symbols,
};

pub fn run(args: Args) -> anyhow::Result<()> {
    validate_args(&args)?;
    let runtime = args.runtime_config();
    print_title_if_needed(runtime);
    let expanded_inputs = expand_inputs(&args)?;
    let prepared = prepare_objects(args, runtime, expanded_inputs)?;
    emit_outputs(prepared)
}

struct PreparedLink {
    args: Args,
    runtime: RuntimeConfig,
    expanded_inputs: Vec<PathBuf>,
    objects: Vec<ObjectFile>,
    summaries: Vec<ObjectSummary>,
    input_names: Vec<String>,
}

fn validate_args(args: &Args) -> anyhow::Result<()> {
    if let Some(align) = args.align {
        if !(2..=256).contains(&align) || !align.is_power_of_two() {
            anyhow::bail!("align size must be power of two in [2, 256]: {align}");
        }
    }
    Ok(())
}

fn print_title_if_needed(runtime: RuntimeConfig) {
    if runtime.title {
        println!("rhlk {}", env!("CARGO_PKG_VERSION"));
    }
}

fn prepare_objects(
    args: Args,
    runtime: RuntimeConfig,
    expanded_inputs: Vec<PathBuf>,
) -> anyhow::Result<PreparedLink> {
    let (objects, summaries, input_names) =
        load_objects_with_requests_paths(&expanded_inputs, runtime.verbose)?;
    let mut objects = objects;
    let mut summaries = summaries;
    let mut input_names = input_names;
    if !args.defines.is_empty() {
        inject_define_symbols(&args, &mut objects, &mut summaries, &mut input_names);
    }
    if runtime.section_info {
        inject_section_info_object(&mut objects, &mut summaries, &mut input_names);
    }
    if let Some(align) = args.align {
        for s in &mut summaries {
            if s.object_align == 2 {
                s.object_align = align;
            }
        }
    }
    validate_unresolved_symbols(&summaries, &input_names, runtime.compat)?;
    validate_start_address_uniqueness(&summaries, &input_names, runtime.compat)?;

    Ok(PreparedLink {
        args,
        runtime,
        expanded_inputs,
        objects,
        summaries,
        input_names,
    })
}

fn emit_outputs(prepared: PreparedLink) -> anyhow::Result<()> {
    let PreparedLink {
        args,
        runtime,
        expanded_inputs,
        objects,
        mut summaries,
        input_names,
    } = prepared;
    let args = &args;
    let layout = plan_layout(&summaries);
    if runtime.section_info {
        update_section_info_rsize(&mut summaries, &layout);
    }
    if runtime.verbose {
        println!("layout totals:");
        for (section, size) in &layout.total_size_by_section {
            println!("  {section:?}: {size}");
        }
        println!(
            "layout diagnostics: common_conflicts={} common_warnings={}",
            layout.diagnostics.common_conflicts, layout.diagnostics.common_warnings
        );
    }

    let output = resolve_output_path(args, &expanded_inputs);
    let output_s = output.to_string_lossy();
    let options = OutputOptions {
        format: match runtime.output_request {
            OutputRequest::X => OutputFormat::X,
            OutputRequest::R => OutputFormat::R,
            OutputRequest::Mcs => OutputFormat::Mcs,
        },
        relocation_check: match runtime.relocation_check {
            RelocationCheckMode::Strict => RelocationCheck::Strict,
            RelocationCheckMode::Skip => RelocationCheck::Skip,
        },
        bss_policy: match runtime.bss_mode {
            BssMode::Include => BssPolicy::Include,
            BssMode::Omit => BssPolicy::Omit,
        },
        symbol_table: match runtime.symbol_mode {
            SymbolMode::Keep => SymbolTablePolicy::Keep,
            SymbolMode::Cut => SymbolTablePolicy::Cut,
        },
        base_address: runtime.base_address,
        load_mode: runtime.load_mode,
        section_info: runtime.section_info,
        g2lk_mode: matches!(runtime.g2lk_mode, G2lkMode::On),
        compat: runtime.compat,
    };
    write_output(
        output_s.as_ref(),
        options,
        &objects,
        &input_names,
        &summaries,
        &layout,
    )?;
    if runtime.verbose {
        println!("wrote output: {}", output.display());
    }
    if let Some(map_output) = resolve_map_output(args.map.as_deref(), Some(output.as_path()), &expanded_inputs) {
        let map_output_s = map_output.to_string_lossy();
        write_map(
            output_s.as_ref(),
            map_output_s.as_ref(),
            &summaries,
            &layout,
            &input_names,
        )?;
        if runtime.verbose {
            println!("wrote map: {}", map_output.display());
        }
    }

    if runtime.verbose {
        println!("rhlk: parsed {} input file(s)", input_names.len());
    }
    Ok(())
}

fn validate_start_address_uniqueness(
    summaries: &[ObjectSummary],
    input_names: &[String],
    compat: bool,
) -> anyhow::Result<()> {
    let mut start_seen = false;
    for (idx, summary) in summaries.iter().enumerate() {
        if summary.start_address.is_none() {
            continue;
        }
        if start_seen {
            let name = Path::new(&input_names[idx])
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(&input_names[idx]);
            if compat {
                anyhow::bail!("複数の実行開始アドレスを指定することはできません in {name}");
            } else {
                anyhow::bail!("multiple start addresses cannot be specified in {name}");
            }
        }
        start_seen = true;
    }
    Ok(())
}

pub(crate) fn inject_section_info_object(
    objects: &mut Vec<ObjectFile>,
    summaries: &mut Vec<ObjectSummary>,
    input_names: &mut Vec<String>,
) {
    const SYS_INFO_LEN: u32 = 0x40;
    let commands = vec![
        Command::SourceFile {
            size: 0,
            name: b"*SYSTEM*".to_vec(),
        },
        Command::Header {
            section: 0x01,
            size: 0,
            name: b"text".to_vec(),
        },
        Command::Header {
            section: 0x02,
            size: 0,
            name: b"data".to_vec(),
        },
        Command::Header {
            section: 0x03,
            size: 0,
            name: b"bss".to_vec(),
        },
        Command::Header {
            section: 0x04,
            size: 0,
            name: b"stack".to_vec(),
        },
        Command::Header {
            section: 0x05,
            size: 0,
            name: b"rdata".to_vec(),
        },
        Command::Header {
            section: 0x06,
            size: 0,
            name: b"rbss".to_vec(),
        },
        Command::Header {
            section: 0x07,
            size: 0,
            name: b"rstack".to_vec(),
        },
        Command::Header {
            section: 0x08,
            size: 0,
            name: b"rldata".to_vec(),
        },
        Command::Header {
            section: 0x09,
            size: 0,
            name: b"rlbss".to_vec(),
        },
        Command::Header {
            section: 0x0a,
            size: 0,
            name: b"rlstack".to_vec(),
        },
        Command::DefineSymbol {
            section: 0x02,
            value: 0,
            name: b"___size_info".to_vec(),
        },
        Command::DefineSymbol {
            section: 0x00,
            value: 0,
            name: b"___rsize".to_vec(),
        },
        Command::ChangeSection { section: 0x02 },
        Command::DefineSpace { size: SYS_INFO_LEN },
        Command::End,
    ];
    let obj = ObjectFile {
        commands,
        scd_tail: Vec::new(),
    };
    let sum = resolve_object(&obj);
    objects.insert(0, obj);
    summaries.insert(0, sum);
    input_names.insert(0, "*SYSTEM*".to_string());
}

pub(crate) fn update_section_info_rsize(summaries: &mut [ObjectSummary], layout: &LayoutPlan) {
    let rsize = layout
        .total_size_by_section
        .get(&SectionKind::RData)
        .copied()
        .unwrap_or(0)
        .saturating_add(
            layout
                .total_size_by_section
                .get(&SectionKind::RBss)
                .copied()
                .unwrap_or(0),
        )
        .saturating_add(
            layout
                .total_size_by_section
                .get(&SectionKind::RCommon)
                .copied()
                .unwrap_or(0),
        )
        .saturating_add(
            layout
                .total_size_by_section
                .get(&SectionKind::RStack)
                .copied()
                .unwrap_or(0),
        )
        .saturating_add(
            layout
                .total_size_by_section
                .get(&SectionKind::RLData)
                .copied()
                .unwrap_or(0),
        )
        .saturating_add(
            layout
                .total_size_by_section
                .get(&SectionKind::RLBss)
                .copied()
                .unwrap_or(0),
        )
        .saturating_add(
            layout
                .total_size_by_section
                .get(&SectionKind::RLCommon)
                .copied()
                .unwrap_or(0),
        )
        .saturating_add(
            layout
                .total_size_by_section
                .get(&SectionKind::RLStack)
                .copied()
                .unwrap_or(0),
        );
    for summary in summaries.iter_mut() {
        for sym in &mut summary.symbols {
            if sym.section == SectionKind::Abs && sym.name == b"___rsize" {
                sym.value = rsize;
            }
        }
    }
}

pub(crate) fn resolve_output_path(args: &Args, inputs: &[PathBuf]) -> PathBuf {
    let explicit = args.output.is_some();
    let base = if let Some(out) = args.output.as_ref() {
        out.clone()
    } else if let Some(first) = inputs.first() {
        if let Some(stem) = first.file_stem().and_then(|s| s.to_str()) {
            if let Some(parent) = first.parent() {
                if parent.as_os_str().is_empty() {
                    PathBuf::from(stem)
                } else {
                    parent.join(stem)
                }
            } else {
                PathBuf::from(stem)
            }
        } else {
            first.clone()
        }
    } else {
        PathBuf::from("a")
    };
    if base.extension().is_some() {
        return base;
    }
    let mut out = base;
    if args.output_flags.make_mcs {
        out.set_extension("mcs");
        return out;
    }
    if args.format.r_format {
        out.set_extension("r");
        return out;
    }
    let add_x = if args.output_flags.opt_an {
        !explicit
    } else {
        !args.format.no_x_ext
    };
    if add_x {
        out.set_extension("x");
    }
    out
}

pub(crate) fn resolve_map_output(
    map_opt: Option<&str>,
    output_opt: Option<&Path>,
    inputs: &[PathBuf],
) -> Option<PathBuf> {
    let raw = map_opt?;
    if !raw.is_empty() {
        let p = PathBuf::from(raw);
        if p.extension().is_some() {
            return Some(p);
        }
        return Some(p.with_extension("map"));
    }
    let p = output_opt
        .map(Path::to_path_buf)
        .or_else(|| inputs.first().cloned())?;
    let stem = p.file_stem()?.to_string_lossy();
    let mut out = if let Some(parent) = p.parent() {
        parent.join(format!("{stem}.map"))
    } else {
        PathBuf::from(format!("{stem}.map"))
    };
    if out.as_os_str().is_empty() {
        out = PathBuf::from("a.map");
    }
    Some(out)
}

pub(crate) fn validate_unresolved_symbols(summaries: &[ObjectSummary], input_names: &[String], compat: bool) -> anyhow::Result<()> {
    let mut defs = HashSet::<Vec<u8>>::new();
    for s in summaries {
        for sym in &s.symbols {
            defs.insert(sym.name.clone());
        }
    }
    let mut messages = Vec::<String>::new();
    for (idx, s) in summaries.iter().enumerate() {
        for xr in &s.xrefs {
            if defs.contains(&xr.name) {
                continue;
            }
            let name = String::from_utf8_lossy(&xr.name);
            let file = input_names.get(idx).cloned().unwrap_or_else(|| "<unknown>".to_string());
            if compat {
                messages.push(format!("未定義シンボル: {name} in {file}"));
            } else {
                messages.push(format!("unresolved symbol: {name} in {file}"));
            }
        }
    }
    if messages.is_empty() {
        return Ok(());
    }
    messages.sort();
    messages.dedup();
    anyhow::bail!("{}", messages.join("\n"));
}
