use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use encoding_rs::SHIFT_JIS;
use regex::Regex;

fn get_paths() -> HashMap<&'static str, PathBuf> {
    let mut m = HashMap::new();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    m.insert("root", root.clone());
    m.insert("test_dir", root.join("external/hlkx/tests"));
    m.insert("case_file", root.join("tests/compat/hlkx_cases.tsv"));
    m.insert("fixture_dir", root.join("tests/compat/fixtures"));
    m.insert("artifact_dir", root.join("artifacts/hlkx-regression"));
    m.insert("run68_bin", root.join("external/run68x/build/run68"));
    m.insert("toolchain_bin_dir", root.join("external/toolchain/bin"));
    m
}

fn get_run68_cmd() -> String {
    let paths = get_paths();
    if paths["run68_bin"].exists() {
        paths["run68_bin"].to_string_lossy().to_string()
    } else {
        "run68".to_string()
    }
}

fn get_has_cmd() -> Vec<String> {
    let paths = get_paths();
    let run68 = get_run68_cmd();
    let bin = paths["toolchain_bin_dir"].join("has060x.x");
    if bin.exists() {
        vec![run68, bin.to_string_lossy().to_string()]
    } else {
        vec![run68, "has060.x".to_string()]
    }
}

fn get_orig_hlk_cmd() -> Vec<String> {
    let paths = get_paths();
    let run68 = get_run68_cmd();
    let bin = paths["toolchain_bin_dir"].join("hlkx.r");
    if bin.exists() {
        vec![run68, bin.to_string_lossy().to_string()]
    } else {
        vec![
            run68,
            paths["root"]
                .join("external/hlkx/build/hlk.x")
                .to_string_lossy()
                .to_string(),
        ]
    }
}

fn toolchain_available() -> bool {
    let paths = get_paths();
    let has = paths["toolchain_bin_dir"].join("has060x.x").exists();
    let hlk = paths["toolchain_bin_dir"].join("hlkx.r").exists()
        || paths["root"]
            .join("external/hlkx/build/hlk.x")
            .exists();
    has && hlk
}

fn assemble_if_needed(src_name: &str, obj_name: &str) -> anyhow::Result<()> {
    let paths = get_paths();
    let src_path = paths["test_dir"].join(src_name);
    let obj_path = paths["test_dir"].join(obj_name);
    let fixture_path = paths["fixture_dir"].join(obj_name);

    if src_path.exists() {
        let rebuild = !obj_path.exists()
            || fs::metadata(&src_path)?.modified()? > fs::metadata(&obj_path)?.modified()?;
        if rebuild {
            let has_cmd = get_has_cmd();
            let mut cmd = Command::new(&has_cmd[0]);
            cmd.args(&has_cmd[1..]);
            cmd.args(["-o", obj_name, src_name]);
            cmd.current_dir(&paths["test_dir"]);
            let status = cmd.status()?;
            if !status.success() {
                anyhow::bail!("Failed to assemble {src_name}");
            }
        }
        return Ok(());
    }
    if fixture_path.exists() {
        fs::copy(&fixture_path, &obj_path)?;
        return Ok(());
    }
    anyhow::bail!("Missing source and fixture for {obj_name}");
}

struct RunResult {
    stdout_and_stderr: String,
    exit_code: i32,
    map_content: Option<String>,
}

fn run_linker(
    out_prefix: &Path,
    out_file_name: &str,
    flags: &str,
    objects: &str,
    is_orig: bool,
) -> anyhow::Result<RunResult> {
    let paths = get_paths();
    let out_file_path = out_prefix.with_extension(out_file_name.split('.').clone().next_back().unwrap_or(""));
    let map_file_path = out_prefix.with_extension("map");

    if out_file_path.exists() {
        let _ = fs::remove_file(&out_file_path);
    }
    if map_file_path.exists() {
        let _ = fs::remove_file(&map_file_path);
    }

    let output = if is_orig {
        let hlk_cmd = get_orig_hlk_cmd();
        let mut cmd = Command::new(&hlk_cmd[0]);
        cmd.args(&hlk_cmd[1..]);
        if !flags.is_empty() {
            cmd.args(flags.split_whitespace());
        }
        cmd.arg("-o");
        cmd.arg(&out_file_path);
        cmd.args(objects.split_whitespace());
        cmd.current_dir(&paths["test_dir"]);
        cmd.output()?
    } else {
        let rhlk_bin = env!("CARGO_BIN_EXE_rhlk");
        let mut cmd = Command::new(rhlk_bin);
        cmd.arg("--compat");
        if !flags.is_empty() {
            cmd.args(flags.split_whitespace());
        }
        cmd.arg("-o");
        cmd.arg(&out_file_path);
        cmd.args(objects.split_whitespace());
        cmd.current_dir(&paths["test_dir"]);
        cmd.output()?
    };

    let exit_code = output.status.code().unwrap_or(-1);

    let stdout_utf8 = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr_utf8 = String::from_utf8_lossy(&output.stderr).into_owned();
    let combined_msg = if is_orig {
        let bytes = [output.stdout, output.stderr].concat();
        let (decoded, _, _) = SHIFT_JIS.decode(&bytes);
        decoded.into_owned()
    } else {
        format!("{stdout_utf8}{stderr_utf8}")
    };



    let map_content = if map_file_path.exists() {
        Some(fs::read_to_string(&map_file_path)?)
    } else {
        let mut resolved_map = None;
        if flags.contains("-p") {
            let mut map_name = None;
            for part in flags.split_whitespace() {
                if let Some(name) = part.strip_prefix("-p") {
                    if !name.is_empty() {
                        map_name = Some(if name.contains('.') {
                            name.to_string()
                        } else {
                            format!("{name}.map")
                        });
                    }
                }
            }
            let map_filename = map_name.unwrap_or_else(|| {
                let out_stem = Path::new(out_file_name)
                    .file_stem()
                    .unwrap()
                    .to_string_lossy();
                format!("{out_stem}.map")
            });
            let expected_map_path = paths["test_dir"].join(&map_filename);
            if expected_map_path.exists() {
                resolved_map = Some(expected_map_path);
            }
        }
        if let Some(map_p) = resolved_map {
            let content = fs::read_to_string(&map_p)?;
            fs::copy(&map_p, &map_file_path)?;
            let _ = fs::remove_file(&map_p);
            Some(content)
        } else {
            None
        }
    };

    Ok(RunResult {
        stdout_and_stderr: combined_msg,
        exit_code,
        map_content,
    })
}

fn normalize_msg(msg: &str) -> String {
    let re_line_feed = Regex::new(r"\r$").unwrap();
    let re_error_prefix = Regex::new(r"(?m)^Error: ").unwrap();
    let re_addr = Regex::new(r" at [0-9A-Fa-f]{8} \((text|data|rdata|rldata)\)").unwrap();
    let re_path1 = Regex::new(r"(実行開始アドレスがファイル先頭ではありません:).*").unwrap();
    let re_path2 = Regex::new(r"(再配置テーブルが使われています:).*").unwrap();
    let re_path3 = Regex::new(r"(再配置対象が奇数アドレスにあります:).*").unwrap();
    let re_path4 = Regex::new(r"(MACS形式ファイルではありません:).*").unwrap();

    let mut out = String::new();
    for line in msg.lines() {
        let line = re_line_feed.replace(line, "");
        let line = re_error_prefix.replace(&line, "");
        let line = re_addr.replace(&line, " at <ADDR> ($1)");
        let line = re_path1.replace(&line, "$1 <PATH>");
        let line = re_path2.replace(&line, "$1 <PATH>");
        let line = re_path3.replace(&line, "$1 <PATH>");
        let line = re_path4.replace(&line, "$1 <PATH>");
        let line = line.replace('～', "〜");
        out.push_str(&line);
        out.push('\n');
    }
    out
}

fn normalize_map(map: &str) -> String {
    let re_fmt1 = Regex::new(r"^([0-9A-Fa-f]{8})\s+([A-Za-z]+)\s+(.+)$").unwrap();
    let re_fmt2 =
        Regex::new(r"^\s*([^ \t][^:]*)\s*:\s*([0-9A-Fa-f]{8})\s*\(([A-Za-z ]+)\)").unwrap();

    let mut lines = Vec::new();
    for line in map.lines() {
        let line = line.replace('\r', "");
        if let Some(caps) = re_fmt1.captures(&line) {
            let addr = caps[1].to_uppercase();
            let sect = caps[2].to_lowercase();
            let name = caps[3].trim();
            if !name.is_empty() && sect != "unknown" {
                lines.push(format!("{name}\t{addr}\t{sect}"));
            }
            continue;
        }
        if let Some(caps) = re_fmt2.captures(&line) {
            let name = caps[1].trim();
            let addr = caps[2].to_uppercase();
            let sect = caps[3].to_lowercase().replace(' ', "");
            if !name.is_empty() && !sect.is_empty() {
                lines.push(format!("{name}\t{addr}\t{sect}"));
            }
        }
    }
    lines.sort_unstable();
    lines.dedup();
    lines.join("\n") + "\n"
}

fn normalize_map_raw(map: &str) -> String {
    let re_line2 = Regex::new(r"(?i)^A:.*[\\/]([^\\/]+\.x)$").unwrap();
    let mut out = String::new();
    for (i, line) in map.lines().enumerate() {
        let line = line.replace('\r', "");
        if i == 1 {
            let replaced = re_line2.replace(&line, "A:<PATH>\\$1");
            out.push_str(&replaced);
        } else {
            out.push_str(&line);
        }
        out.push('\n');
    }
    out
}

#[test]
#[allow(clippy::too_many_lines)]
fn hlkx_regression() {
    if !toolchain_available() {
        println!("Skipping regression test: toolchain binaries not found.");
        return;
    }

    let paths = get_paths();
    let cases_content = fs::read_to_string(&paths["case_file"]).unwrap();
    let mut failed = false;

    let orig_dir = paths["artifact_dir"].join("orig");
    let rhlk_dir = paths["artifact_dir"].join("rhlk");
    let diff_dir = paths["artifact_dir"].join("diff");
    fs::create_dir_all(&orig_dir).unwrap();
    fs::create_dir_all(&rhlk_dir).unwrap();
    fs::create_dir_all(&diff_dir).unwrap();

    for line in cases_content.lines() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() < 4 {
            continue;
        }
        let name = parts[0];
        let flags_raw = parts[1];
        let flags = if flags_raw == "-" { "" } else { flags_raw };
        let objects = parts[2];
        let ext = parts[3];

        for obj in objects.split_whitespace() {
            let src = obj.replace(".o", ".s");
            assemble_if_needed(&src, obj).expect("Assemble failed");
        }

        let orig_prefix = orig_dir.join(name);
        let rhlk_prefix = rhlk_dir.join(name);
        let diff_file = diff_dir.join(format!("{name}.diff"));

        let orig_res = run_linker(&orig_prefix, &format!("{name}.{ext}"), flags, objects, true)
            .expect("Original linker failed");
        let rhlk_res = run_linker(&rhlk_prefix, &format!("{name}.{ext}"), flags, objects, false)
            .expect("Rhlk failed");

        let mut diffs = Vec::new();

        let orig_msg_norm = normalize_msg(&orig_res.stdout_and_stderr);
        let rhlk_msg_norm = normalize_msg(&rhlk_res.stdout_and_stderr);
        if orig_msg_norm != rhlk_msg_norm {
            diffs.push(format!("[{name}] merged message differs"));
            diffs.push(format!(
                "--- Original:\n{orig_msg_norm}+++ Rhlk:\n{rhlk_msg_norm}"
            ));
        }

        if orig_res.exit_code != rhlk_res.exit_code {
            diffs.push(format!(
                "[{name}] exit code differs: orig={}, rhlk={}",
                orig_res.exit_code, rhlk_res.exit_code
            ));
        }

        let orig_out_path = orig_prefix.with_extension(ext);
        let rhlk_out_path = rhlk_prefix.with_extension(ext);
        if orig_res.exit_code == 0 {
            if !orig_out_path.exists() {
                diffs.push(format!(
                    "[{name}] original HLK succeeded but did not produce {ext}"
                ));
            }
            if rhlk_res.exit_code == 0 && !rhlk_out_path.exists() {
                diffs.push(format!(
                    "[{name}] rhlk succeeded but did not produce {ext}"
                ));
            }
        }
        if orig_out_path.exists() || rhlk_out_path.exists() {
            if !orig_out_path.exists() || !rhlk_out_path.exists() {
                diffs.push(format!("[{name}] output existence differs ({ext})"));
            } else {
                let orig_bytes = fs::read(&orig_out_path).unwrap();
                let rhlk_bytes = fs::read(&rhlk_out_path).unwrap();
                if orig_bytes != rhlk_bytes {
                    diffs.push(format!("[{name}] output binary differs ({ext})"));
                }
            }
        }

        if orig_res.exit_code == 0
            && rhlk_res.exit_code == 0
            && (orig_res.map_content.is_some() || rhlk_res.map_content.is_some())
        {
            match (&orig_res.map_content, &rhlk_res.map_content) {
                (Some(orig_map), Some(rhlk_map)) => {
                    let orig_map_raw = normalize_map_raw(orig_map);
                    let rhlk_map_raw = normalize_map_raw(rhlk_map);
                    if orig_map_raw != rhlk_map_raw {
                        diffs.push(format!(
                            "[{name}] map output differs (raw format, path-normalized)"
                        ));
                        diffs.push(format!(
                            "--- Original Raw Map:\n{orig_map_raw}+++ Rhlk Raw Map:\n{rhlk_map_raw}"
                        ));
                    }
                    let orig_map_norm = normalize_map(orig_map);
                    let rhlk_map_norm = normalize_map(rhlk_map);
                    if orig_map_norm != rhlk_map_norm {
                        diffs.push(format!("[{name}] map output differs (normalized symbols)"));
                        diffs.push(format!(
                            "--- Original Norm Map:\n{orig_map_norm}+++ Rhlk Norm Map:\n{rhlk_map_norm}"
                        ));
                    }
                }
                _ => {
                    diffs.push(format!("[{name}] map output existence differs"));
                }
            }
        }

        if diffs.is_empty() {
            if diff_file.exists() {
                let _ = fs::remove_file(&diff_file);
            }
            println!("PASS {name}");
        } else {
            fs::write(&diff_file, diffs.join("\n")).unwrap();
            println!("FAIL {name} (see {})", diff_file.display());
            failed = true;
        }

        for obj in objects.split_whitespace() {
            let obj_path = paths["test_dir"].join(obj);
            if obj_path.exists() {
                let _ = fs::remove_file(&obj_path);
            }
        }
    }

    assert!(!failed, "Regression mismatch detected.");
}
