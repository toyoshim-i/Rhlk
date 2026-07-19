use std::collections::HashSet;
use crate::cli::Args;
use crate::format::obj::{Command, ObjectFile};
use crate::resolver::{ObjectSummary, resolve_object};

pub fn inject_define_symbols(
    args: &Args,
    objects: &mut Vec<ObjectFile>,
    summaries: &mut Vec<ObjectSummary>,
    input_names: &mut Vec<String>,
) {
    let mut commands = Vec::new();
    for def in &args.defines {
        commands.push(Command::DefineSymbol {
            section: 0x00,
            value: def.value,
            name: def.name.as_bytes().to_vec(),
        });
    }
    commands.push(Command::End);
    let obj = ObjectFile {
        commands,
        scd_tail: Vec::new(),
    };
    let sum = resolve_object(&obj);
    objects.push(obj);
    summaries.push(sum);
    input_names.push("*DEFINE*".to_string());
}

pub fn select_archive_members(
    loaded_summaries: &[ObjectSummary],
    members: &[(String, ObjectFile, ObjectSummary)],
) -> Vec<usize> {
    let mut selected = Vec::<usize>::new();
    let mut selected_mask = vec![false; members.len()];
    let (mut defs, mut unresolved) = build_symbol_sets(loaded_summaries);
    if unresolved.is_empty() {
        return selected;
    }

    loop {
        let mut changed = false;
        for (idx, (_, _, sum)) in members.iter().enumerate() {
            if selected_mask[idx] {
                continue;
            }
            let provides_needed = sum.symbols.iter().any(|s| unresolved.contains(&s.name));
            if !provides_needed {
                continue;
            }
            select_member(
                idx,
                &mut selected,
                &mut selected_mask,
                &mut defs,
                &mut unresolved,
                sum,
            );
            changed = true;
        }
        if !changed {
            break;
        }
    }
    selected
}

fn build_symbol_sets(loaded_summaries: &[ObjectSummary]) -> (HashSet<Vec<u8>>, HashSet<Vec<u8>>) {
    let mut defs = HashSet::<Vec<u8>>::new();
    let mut unresolved = HashSet::<Vec<u8>>::new();
    for sum in loaded_summaries {
        add_defined_symbols(&mut defs, &sum.symbols);
    }
    for sum in loaded_summaries {
        extend_unresolved(&mut unresolved, &defs, &sum.xrefs);
    }
    (defs, unresolved)
}

fn select_member(
    idx: usize,
    selected: &mut Vec<usize>,
    selected_mask: &mut [bool],
    defs: &mut HashSet<Vec<u8>>,
    unresolved: &mut HashSet<Vec<u8>>,
    summary: &ObjectSummary,
) {
    selected.push(idx);
    selected_mask[idx] = true;
    add_defined_symbols(defs, &summary.symbols);
    extend_unresolved(unresolved, defs, &summary.xrefs);
    unresolved.retain(|name| !defs.contains(name));
}

fn add_defined_symbols(defs: &mut HashSet<Vec<u8>>, symbols: &[crate::resolver::Symbol]) {
    defs.extend(symbols.iter().map(|sym| sym.name.clone()));
}

fn extend_unresolved(
    unresolved: &mut HashSet<Vec<u8>>,
    defs: &HashSet<Vec<u8>>,
    xrefs: &[crate::resolver::Symbol],
) -> () {
    unresolved.extend(
        xrefs
            .iter()
            .filter(|xr| !defs.contains(&xr.name))
            .map(|xr| xr.name.clone()),
    );
}

pub fn trim_member_name(name: &str) -> String {
    let mut n = name.trim().to_string();
    if n.ends_with('/') {
        n.pop();
    }
    n
}
