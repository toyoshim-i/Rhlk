use std::collections::{HashMap, HashSet, VecDeque};
use std::env;
use std::path::{Path, PathBuf};

use crate::cli::Args;
use crate::format::FormatError;
use crate::format::obj::{ObjectFile, parse_object};
use crate::resolver::{ObjectSummary, resolve_object};
use super::select_archive_members;

pub fn expand_inputs(args: &Args) -> anyhow::Result<Vec<PathBuf>> {
    let mut expanded_inputs = args.inputs.clone();
    for indirect in &args.indirect_files {
        expanded_inputs.extend(load_indirect_inputs(indirect)?);
    }
    expanded_inputs.extend(resolve_lib_inputs(args)?);
    if expanded_inputs.is_empty() {
        anyhow::bail!("no input files")
    }
    Ok(expanded_inputs)
}

fn load_indirect_inputs(path: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let text = std::fs::read_to_string(path)
        .map_err(|_| anyhow::anyhow!("ファイルがありません: {}", path.display()))?;
    Ok(text
        .split_whitespace()
        .map(PathBuf::from)
        .collect::<Vec<_>>())
}

pub fn resolve_lib_inputs(args: &Args) -> anyhow::Result<Vec<PathBuf>> {
    let mut out = Vec::<PathBuf>::new();
    if args.libs.is_empty() && !args.system.use_env_lib {
        return Ok(out);
    }
    let mut search_paths = args.lib_paths.clone();
    if args.system.use_env_lib {
        if let Some(v) = env::var_os("LIB") {
            search_paths.extend(env::split_paths(&v));
        }
    }
    for lib in &args.libs {
        let file = format!("lib{lib}.a");
        let mut resolved = None::<PathBuf>;
        for dir in &search_paths {
            let c = dir.join(&file);
            if c.exists() {
                resolved = Some(c);
                break;
            }
        }
        if resolved.is_none() {
            let c = PathBuf::from(&file);
            if c.exists() {
                resolved = Some(c);
            }
        }
        let Some(path) = resolved else {
            anyhow::bail!("ファイルがありません: {file}");
        };
        out.push(path);
    }
    Ok(out)
}

pub fn load_objects_with_requests_paths(
    initial_inputs: &[PathBuf],
    verbose: bool,
) -> anyhow::Result<(Vec<ObjectFile>, Vec<ObjectSummary>, Vec<String>)> {
    const MAX_ARCHIVE_VISITS: usize = 64;
    let mut objects = Vec::new();
    let mut summaries = Vec::new();
    let mut input_names = Vec::new();
    let mut pending = VecDeque::<PathBuf>::new();
    let mut loaded = HashSet::<PathBuf>::new();
    let mut archive_visits = HashMap::<PathBuf, usize>::new();

    pending.extend(initial_inputs.iter().cloned());

    while let Some(path) = pending.pop_front() {
        let abs = absolutize_path(&path)?;
        let archive_like = is_archive_like(&path);
        if archive_like {
            let cnt = archive_visits.entry(abs.clone()).or_insert(0);
            *cnt += 1;
            if *cnt > MAX_ARCHIVE_VISITS {
                let name = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or_else(|| path.to_str().unwrap_or("<non-utf8>"));
                anyhow::bail!("archive request loop detected: {name}");
            }
        }
        if !archive_like {
            if loaded.contains(&abs) {
                continue;
            }
            loaded.insert(abs.clone());
        }
        let bytes = std::fs::read(&abs).map_err(|_| {
            let name = display_name(&path);
            anyhow::anyhow!("ファイルがありません: {name}")
        })?;
        match parse_object(&bytes) {
            Ok(object) => {
                let summary = resolve_object(&object);
                let label = path.to_string_lossy().to_string();
                let mut state = LoadState {
                    verbose,
                    pending: &mut pending,
                    base_dir: abs.parent().unwrap_or(Path::new(".")),
                    objects: &mut objects,
                    summaries: &mut summaries,
                    input_names: &mut input_names,
                };
                state.add_loaded_object(label, object, summary)?;
            }
            Err(FormatError::UnsupportedCommand(_)) if archive_like && is_ar_archive(&bytes) => {
                let members = parse_ar_members(&bytes)?;
                if members.is_empty() {
                    let name = display_name(&path);
                    anyhow::bail!("archive has no members: {name}");
                }
                let base_dir = abs.parent().unwrap_or(Path::new("."));
                let mut parsed_members = Vec::new();
                for (member_name, payload) in members {
                    let object = parse_object(&payload).map_err(|e| {
                        anyhow::anyhow!("{}({}): {}", path.to_string_lossy(), member_name, e)
                    })?;
                    let summary = resolve_object(&object);
                    parsed_members.push((member_name, object, summary));
                }
                let select_indices = select_archive_members(&summaries, &parsed_members);
                let mut selected = vec![false; parsed_members.len()];
                for idx in select_indices {
                    if let Some(slot) = selected.get_mut(idx) {
                        *slot = true;
                    }
                }
                let mut state = LoadState {
                    verbose,
                    pending: &mut pending,
                    base_dir,
                    objects: &mut objects,
                    summaries: &mut summaries,
                    input_names: &mut input_names,
                };
                for (idx, (member_name, object, summary)) in parsed_members.into_iter().enumerate() {
                    if !selected.get(idx).copied().unwrap_or(false) {
                        continue;
                    }
                    let label = format!("{}({})", path.to_string_lossy(), member_name);
                    state.add_loaded_object(label, object, summary)?;
                }
            }
            Err(e) => {
                let name = display_name(&path);
                anyhow::bail!("{name}: {e}");
            }
        }
    }

    Ok((objects, summaries, input_names))
}

struct LoadState<'a> {
    verbose: bool,
    pending: &'a mut VecDeque<PathBuf>,
    base_dir: &'a Path,
    objects: &'a mut Vec<ObjectFile>,
    summaries: &'a mut Vec<ObjectSummary>,
    input_names: &'a mut Vec<String>,
}

impl LoadState<'_> {
    fn add_loaded_object(
        &mut self,
        label: String,
        object: ObjectFile,
        summary: ObjectSummary,
    ) -> anyhow::Result<()> {
        if self.verbose {
            println!("parsed {}: {} commands", label, object.commands.len());
            println!(
                "  align={} sections: declared={} observed={} symbols={} xrefs={} requests={}",
                summary.object_align,
                summary.declared_section_sizes.len(),
                summary.observed_section_usage.len(),
                summary.symbols.len(),
                summary.xrefs.len(),
                summary.requests.len()
            );
        }
        enqueue_requests(self.pending, self.base_dir, &summary.requests)?;
        self.objects.push(object);
        self.summaries.push(summary);
        self.input_names.push(label);
        Ok(())
    }
}

pub fn display_name(path: &Path) -> String {
    path.file_name()
        .and_then(|s| s.to_str())
        .map_or_else(
            || path.to_string_lossy().to_string(),
            std::string::ToString::to_string,
        )
}

fn enqueue_requests(
    pending: &mut VecDeque<PathBuf>,
    base_dir: &Path,
    requests: &[Vec<u8>],
) -> anyhow::Result<()> {
    for req in requests {
        let req_name = String::from_utf8_lossy(req).to_string();
        let req_path = resolve_requested_path(base_dir, &req_name)
            .ok_or_else(|| anyhow::anyhow!("ファイルがありません: {req_name}"))?;
        pending.push_back(req_path);
    }
    Ok(())
}

fn resolve_requested_path(base_dir: &Path, req_name: &str) -> Option<PathBuf> {
    let req = Path::new(req_name);
    let mut candidates = Vec::<PathBuf>::new();
    if req.is_absolute() {
        push_candidate_variants(&mut candidates, req);
    } else {
        let base_relative = base_dir.join(req);
        push_candidate_variants(&mut candidates, &base_relative);
        push_candidate_variants(&mut candidates, req);
    }
    candidates.into_iter().find(|c| c.exists())
}

fn push_candidate_variants(candidates: &mut Vec<PathBuf>, base: &Path) {
    candidates.push(base.to_path_buf());
    if base.extension().is_none() {
        for ext in ["o", "obj", "a", "lib"] {
            candidates.push(base.with_extension(ext));
        }
    }
}

fn absolutize_path(path: &Path) -> anyhow::Result<PathBuf> {
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    let cwd = std::env::current_dir()?;
    Ok(cwd.join(path))
}

fn is_archive_like(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
        return false;
    };
    ext.eq_ignore_ascii_case("a") || ext.eq_ignore_ascii_case("lib")
}

pub fn is_ar_archive(bytes: &[u8]) -> bool {
    bytes.starts_with(b"!<arch>\n")
}

pub fn parse_ar_members(bytes: &[u8]) -> anyhow::Result<Vec<(String, Vec<u8>)>> {
    const GLOBAL_HEADER_SIZE: usize = 8;
    if !is_ar_archive(bytes) {
        anyhow::bail!("not ar archive");
    }
    let mut out = Vec::new();
    let mut gnu_long_names: Option<Vec<u8>> = None;
    let mut pos = GLOBAL_HEADER_SIZE;
    while pos < bytes.len() {
        let header = parse_ar_member_header(bytes, &mut pos)?;
        if bytes.len().saturating_sub(pos) < header.size {
            anyhow::bail!("invalid ar member size");
        }
        let mut data = bytes[pos..pos + header.size].to_vec();
        pos += header.size;
        if pos % 2 == 1 {
            pos = pos.saturating_add(1);
        }

        if header.raw_name == "/" {
            continue;
        }
        if header.raw_name == "//" {
            gnu_long_names = Some(data);
            continue;
        }
        if let Some(rest) = header.raw_name.strip_prefix("#1/") {
            let n = rest.parse::<usize>()?;
            if data.len() < n {
                anyhow::bail!("invalid BSD ar extended name");
            }
            let name = super::symbols::trim_member_name(&String::from_utf8_lossy(&data[..n]));
            data = data[n..].to_vec();
            out.push((name, data));
            continue;
        }
        if let Some(rest) = header.raw_name.strip_prefix('/') {
            if let Ok(offset) = rest.parse::<usize>() {
                if let Some(name) = resolve_gnu_long_name(gnu_long_names.as_deref(), offset) {
                    out.push((name, data));
                    continue;
                }
                anyhow::bail!("invalid GNU long-name reference: /{offset}");
            }
            anyhow::bail!("unsupported ar special member name: {}", header.raw_name);
        }
        out.push((super::symbols::trim_member_name(&header.raw_name), data));
    }
    Ok(out)
}

struct ArMemberHeader {
    raw_name: String,
    size: usize,
}

fn parse_ar_member_header(bytes: &[u8], pos: &mut usize) -> anyhow::Result<ArMemberHeader> {
    const MEMBER_HEADER_SIZE: usize = 60;
    if bytes.len().saturating_sub(*pos) < MEMBER_HEADER_SIZE {
        anyhow::bail!("invalid ar header");
    }
    let header_bytes = &bytes[*pos..*pos + MEMBER_HEADER_SIZE];
    *pos += MEMBER_HEADER_SIZE;
    if &header_bytes[58..60] != b"`\n" {
        anyhow::bail!("invalid ar header magic");
    }
    let size_str = std::str::from_utf8(&header_bytes[48..58])?.trim();
    let size = size_str.parse::<usize>()?;
    let raw_name = std::str::from_utf8(&header_bytes[0..16])?.trim().to_string();
    Ok(ArMemberHeader { raw_name, size })
}

fn resolve_gnu_long_name(table: Option<&[u8]>, offset: usize) -> Option<String> {
    let t = table?;
    if offset >= t.len() {
        return None;
    }
    let mut end = offset;
    while end < t.len() {
        if t[end] == b'\n' {
            break;
        }
        end += 1;
    }
    let raw = String::from_utf8_lossy(&t[offset..end]).to_string();
    Some(super::symbols::trim_member_name(raw.trim_end_matches('/')))
}
