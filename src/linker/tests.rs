use super::{
    inject_define_symbols, is_ar_archive, load_objects_with_requests_paths,
    parse_ar_members, resolve_lib_inputs, run,
    select_archive_members,
};
// Helper functions defined in pipeline are tested here
use super::pipeline::{
    inject_section_info_object, resolve_map_output, resolve_output_path,
    update_section_info_rsize, validate_unresolved_symbols,
};

use crate::cli::{Args, DefineArg};
use crate::layout::plan_layout;
use crate::format::obj::{Command, ObjectFile, parse_object};
use crate::resolver::{SectionKind, resolve_object};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

fn make_simple_ar(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"!<arch>\n");
    for (name, data) in entries {
        let mut name_field = format!("{name}/");
        if name_field.len() > 16 {
            name_field.truncate(16);
        }
        while name_field.len() < 16 {
            name_field.push(' ');
        }
        let mut size_field = data.len().to_string();
        while size_field.len() < 10 {
            size_field.insert(0, ' ');
        }
        let header = format!("{name_field}{:>12}{:>6}{:>6}{:>8}{size_field}`\n", 0, 0, 0, 0);
        out.extend_from_slice(header.as_bytes());
        out.extend_from_slice(data);
        if data.len() % 2 == 1 {
            out.push(b'\n');
        }
    }
    out
}

fn obj_with_xref_and_request(xref: &str, req: &str) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&[0xb2, 0xff, 0x00, 0x00, 0x00, 0x01]);
    out.extend_from_slice(xref.as_bytes());
    out.push(0x00);
    if out.len() % 2 == 1 {
        out.push(0x00);
    }
    out.extend_from_slice(&[0xe0, 0x01]);
    out.extend_from_slice(req.as_bytes());
    out.push(0x00);
    if out.len() % 2 == 1 {
        out.push(0x00);
    }
    out.extend_from_slice(&[0x00, 0x00]);
    out
}

fn obj_with_xref(xref: &str) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&[0xb2, 0xff, 0x00, 0x00, 0x00, 0x01]);
    out.extend_from_slice(xref.as_bytes());
    out.push(0x00);
    if out.len() % 2 == 1 {
        out.push(0x00);
    }
    out.extend_from_slice(&[0x00, 0x00]);
    out
}

fn obj_with_def(name: &str) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&[0xb2, 0x01, 0x00, 0x00, 0x00, 0x00]);
    out.extend_from_slice(name.as_bytes());
    out.push(0x00);
    if out.len() % 2 == 1 {
        out.push(0x00);
    }
    out.extend_from_slice(&[0x00, 0x00]);
    out
}

fn obj_with_def_and_xref(def: &str, xref: &str) -> Vec<u8> {
    let mut out = obj_with_def(def);
    out.truncate(out.len().saturating_sub(2)); // remove end
    out.extend_from_slice(&[0xb2, 0xff, 0x00, 0x00, 0x00, 0x01]);
    out.extend_from_slice(xref.as_bytes());
    out.push(0x00);
    if out.len() % 2 == 1 {
        out.push(0x00);
    }
    out.extend_from_slice(&[0x00, 0x00]);
    out
}

fn make_gnu_longname_ar(long_name: &str, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"!<arch>\n");
    let mut long_table = Vec::new();
    long_table.extend_from_slice(long_name.as_bytes());
    long_table.extend_from_slice(b"/\n");

    let mut long_name_header = String::from("//");
    while long_name_header.len() < 16 {
        long_name_header.push(' ');
    }
    let mut size_field = long_table.len().to_string();
    while size_field.len() < 10 {
        size_field.insert(0, ' ');
    }
    let header = format!("{long_name_header}{:>12}{:>6}{:>6}{:>8}{size_field}`\n", 0, 0, 0, 0);
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(&long_table);
    if long_table.len() % 2 == 1 {
        out.push(b'\n');
    }

    let mut member_name = String::from("/0");
    while member_name.len() < 16 {
        member_name.push(' ');
    }
    let mut mem_size = payload.len().to_string();
    while mem_size.len() < 10 {
        mem_size.insert(0, ' ');
    }
    let header2 = format!("{member_name}{:>12}{:>6}{:>6}{:>8}{mem_size}`\n", 0, 0, 0, 0);
    out.extend_from_slice(header2.as_bytes());
    out.extend_from_slice(payload);
    if payload.len() % 2 == 1 {
        out.push(b'\n');
    }
    out
}

fn make_bsd_longname_ar(long_name: &str, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"!<arch>\n");
    let mut name_field = format!("#1/{}", long_name.len());
    while name_field.len() < 16 {
        name_field.push(' ');
    }
    let size_total = long_name.len() + payload.len();
    let mut size_field = size_total.to_string();
    while size_field.len() < 10 {
        size_field.insert(0, ' ');
    }
    let header = format!("{name_field}{:>12}{:>6}{:>6}{:>8}{size_field}`\n", 0, 0, 0, 0);
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(long_name.as_bytes());
    out.extend_from_slice(payload);
    if size_total % 2 == 1 {
        out.push(b'\n');
    }
    out
}

#[test]
fn loads_requested_object_from_same_directory() {
    let uniq = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("time")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("rhlk-linker-test-{uniq}"));
    fs::create_dir_all(&dir).expect("mkdir");

    let main = dir.join("main.o");
    let sub = dir.join("sub.o");

    fs::write(&main, [0xe0, 0x01, b's', b'u', b'b', b'.', b'o', 0x00, 0x00, 0x00]).expect("write main");
    fs::write(&sub, [0x00, 0x00]).expect("write sub");

    let (_, _, names) =
        load_objects_with_requests_paths(std::slice::from_ref(&main), false).expect("load");
    assert_eq!(names.len(), 2);
    assert_eq!(names[0], main.to_string_lossy());
    assert!(names.iter().any(|v| v.ends_with("sub.o")));

    let _ = fs::remove_file(main);
    let _ = fs::remove_file(sub);
    let _ = fs::remove_dir(dir);
}

#[test]
fn reports_missing_requested_object() {
    let uniq = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("time")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("rhlk-linker-test-{uniq}"));
    fs::create_dir_all(&dir).expect("mkdir");

    let main = dir.join("main.o");
    fs::write(&main, [0xe0, 0x01, b'n', b'o', b'n', b'e', b'.', b'o', 0x00, 0x00]).expect("write main");

    let err = load_objects_with_requests_paths(std::slice::from_ref(&main), false)
        .expect_err("must fail");
    assert!(err.to_string().contains("ファイルがありません: none.o"));

    let _ = fs::remove_file(main);
    let _ = fs::remove_dir(dir);
}

#[test]
fn resolves_requested_object_with_o_extension() {
    let uniq = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("time")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("rhlk-linker-test-{uniq}"));
    fs::create_dir_all(&dir).expect("mkdir");

    let main = dir.join("main.o");
    let sub = dir.join("sub.o");

    fs::write(&main, [0xe0, 0x01, b's', b'u', b'b', 0x00, 0x00, 0x00]).expect("write main");
    fs::write(&sub, [0x00, 0x00]).expect("write sub");

    let (_, _, names) =
        load_objects_with_requests_paths(std::slice::from_ref(&main), false).expect("load");
    assert_eq!(names.len(), 2);
    assert!(names.iter().any(|v| v.ends_with("sub.o")));

    let _ = fs::remove_file(main);
    let _ = fs::remove_file(sub);
    let _ = fs::remove_dir(dir);
}

#[test]
fn resolves_requested_archive_with_a_extension() {
    let uniq = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("time")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("rhlk-linker-test-{uniq}"));
    fs::create_dir_all(&dir).expect("mkdir");
    let main = dir.join("main.o");
    let lib = dir.join("libx.a");

    fs::write(&main, obj_with_xref_and_request("foo", "libx")).expect("write main");
    let ar = make_simple_ar(&[("foo.o", &obj_with_def("foo"))]);
    fs::write(&lib, ar).expect("write lib");

    let (_, sums, names) =
        load_objects_with_requests_paths(std::slice::from_ref(&main), false).expect("load");
    validate_unresolved_symbols(&sums, &names, true).expect("resolved");
    assert!(names.iter().any(|v| v.ends_with("libx.a(foo.o)")));

    let _ = fs::remove_file(main);
    let _ = fs::remove_file(lib);
    let _ = fs::remove_dir(dir);
}

#[test]
fn resolves_l_option_library_from_l_path() {
    let uniq = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("time")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("rhlk-linker-test-{uniq}"));
    fs::create_dir_all(&dir).expect("mkdir");
    let lib = dir.join("libfoo.a");
    fs::write(&lib, make_simple_ar(&[("x.o", &[0x00, 0x00])])).expect("write lib");
    let args = Args {
        lib_paths: vec![dir.clone()],
        libs: vec!["foo".to_string()],
        ..Args::default()
    };
    let libs = resolve_lib_inputs(&args).expect("resolve");
    assert_eq!(libs.len(), 1);
    assert_eq!(libs[0], lib);
    let _ = fs::remove_file(lib);
    let _ = fs::remove_dir(dir);
}

#[test]
fn request_resolution_prefers_input_base_dir_over_cwd() {
    let uniq = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("time")
        .as_nanos();
    let root = std::env::temp_dir().join(format!("rhlk-linker-test-{uniq}"));
    let dir_input = root.join("input");
    let dir_cwd = root.join("cwd");
    fs::create_dir_all(&dir_input).expect("mkdir input");
    fs::create_dir_all(&dir_cwd).expect("mkdir cwd");

    let main = dir_input.join("main.o");
    let sub_input = dir_input.join("sub.o");
    let sub_cwd = dir_cwd.join("sub.o");
    fs::write(&main, [0xe0, 0x01, b's', b'u', b'b', 0x00, 0x00, 0x00]).expect("write main");
    fs::write(&sub_input, [0x00, 0x00]).expect("write sub input");
    fs::write(&sub_cwd, [0x00, 0x00]).expect("write sub cwd");

    let prev = std::env::current_dir().expect("cwd");
    std::env::set_current_dir(&dir_cwd).expect("chdir");
    let (_, _, names) =
        load_objects_with_requests_paths(std::slice::from_ref(&main), false).expect("load");
    std::env::set_current_dir(prev).expect("restore cwd");

    assert_eq!(names.len(), 2);
    assert_eq!(names[1], sub_input.to_string_lossy());

    let _ = fs::remove_file(main);
    let _ = fs::remove_file(sub_input);
    let _ = fs::remove_file(sub_cwd);
    let _ = fs::remove_dir(&dir_input);
    let _ = fs::remove_dir(&dir_cwd);
    let _ = fs::remove_dir(root);
}

#[test]
fn loads_archive_members_by_unresolved_xref() {
    let uniq = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("time")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("rhlk-linker-test-{uniq}"));
    fs::create_dir_all(&dir).expect("mkdir");

    let main = dir.join("main.o");
    let lib = dir.join("libx.a");
    fs::write(&main, obj_with_xref_and_request("foo", "libx.a")).expect("write main");
    let ar = make_simple_ar(&[("foo.o", &obj_with_def("foo")), ("bar.o", &obj_with_def("bar"))]);
    fs::write(&lib, ar).expect("write lib");

    let (_, _, names) =
        load_objects_with_requests_paths(std::slice::from_ref(&main), false).expect("must load");
    assert_eq!(names.len(), 2);
    assert!(names.iter().any(|v| v.ends_with("libx.a(foo.o)")));
    assert!(!names.iter().any(|v| v.ends_with("libx.a(bar.o)")));

    let _ = fs::remove_file(main);
    let _ = fs::remove_file(lib);
    let _ = fs::remove_dir(dir);
}

#[test]
fn parses_simple_ar_members() {
    let ar = make_simple_ar(&[("x.o", &[0x00, 0x00]), ("y.o", &[0x10, 0x00, 0x00, 0x00])]);
    assert!(is_ar_archive(&ar));
    let members = parse_ar_members(&ar).expect("parse");
    assert_eq!(members.len(), 2);
    assert_eq!(members[0].0, "x.o");
    assert_eq!(members[0].1, vec![0x00, 0x00]);
    assert_eq!(members[1].0, "y.o");
    assert_eq!(members[1].1, vec![0x10, 0x00, 0x00, 0x00]);
}

#[test]
fn parses_gnu_longname_ar_members() {
    let ar = make_gnu_longname_ar("very_long_name_member.o", &[0x00, 0x00]);
    let members = parse_ar_members(&ar).expect("parse");
    assert_eq!(members.len(), 1);
    assert_eq!(members[0].0, "very_long_name_member.o");
    assert_eq!(members[0].1, vec![0x00, 0x00]);
}

#[test]
fn parses_bsd_longname_ar_members() {
    let ar = make_bsd_longname_ar("bsd_long_name_member.o", &[0x00, 0x00]);
    let members = parse_ar_members(&ar).expect("parse");
    assert_eq!(members.len(), 1);
    assert_eq!(members[0].0, "bsd_long_name_member.o");
    assert_eq!(members[0].1, vec![0x00, 0x00]);
}

#[test]
fn rejects_invalid_gnu_longname_reference() {
    let mut ar = Vec::new();
    ar.extend_from_slice(b"!<arch>\n");
    let mut name = String::from("/12");
    while name.len() < 16 {
        name.push(' ');
    }
    let mut size = String::from("2");
    while size.len() < 10 {
        size.insert(0, ' ');
    }
    let header = format!("{name}{:>12}{:>6}{:>6}{:>8}{size}`\n", 0, 0, 0, 0);
    ar.extend_from_slice(header.as_bytes());
    ar.extend_from_slice(&[0x00, 0x00]);

    let err = parse_ar_members(&ar).expect_err("must fail");
    assert!(err.to_string().contains("invalid GNU long-name reference"));
}

#[test]
fn selects_archive_member_that_resolves_unresolved_xref() {
    let main_bytes = obj_with_xref_and_request("foo", "libx.a");
    let main = parse_object(&main_bytes).expect("main parse");
    let main_sum = resolve_object(&main);

    let foo_obj = parse_object(&obj_with_def("foo")).expect("foo parse");
    let foo_sum = resolve_object(&foo_obj);
    let bar_obj = parse_object(&obj_with_def("bar")).expect("bar parse");
    let bar_sum = resolve_object(&bar_obj);

    let members = vec![
        ("foo.o".to_string(), foo_obj.clone(), foo_sum.clone()),
        ("bar.o".to_string(), bar_obj.clone(), bar_sum.clone()),
    ];
    let picked = select_archive_members(&[main_sum], &members);
    assert_eq!(picked, vec![0]);
}

#[test]
fn selects_archive_members_with_dependency_chain() {
    let main_bytes = obj_with_xref_and_request("foo", "libx.a");
    let main = parse_object(&main_bytes).expect("main parse");
    let main_sum = resolve_object(&main);

    let foo_obj = parse_object(&obj_with_def_and_xref("foo", "bar")).expect("foo parse");
    let foo_sum = resolve_object(&foo_obj);
    let bar_obj = parse_object(&obj_with_def("bar")).expect("bar parse");
    let bar_sum = resolve_object(&bar_obj);

    let members = vec![
        ("foo.o".to_string(), foo_obj, foo_sum),
        ("bar.o".to_string(), bar_obj, bar_sum),
    ];
    let picked = select_archive_members(&[main_sum], &members);
    assert_eq!(picked, vec![0, 1]);
}

#[test]
fn rescans_archive_from_head_after_new_unresolved() {
    let main_bytes = obj_with_xref_and_request("foo", "libx.a");
    let main = parse_object(&main_bytes).expect("main parse");
    let main_sum = resolve_object(&main);

    let bar_obj = parse_object(&obj_with_def("bar")).expect("bar parse");
    let bar_sum = resolve_object(&bar_obj);
    let foo_obj = parse_object(&obj_with_def_and_xref("foo", "bar")).expect("foo parse");
    let foo_sum = resolve_object(&foo_obj);

    let members = vec![
        ("bar.o".to_string(), bar_obj, bar_sum),
        ("foo.o".to_string(), foo_obj, foo_sum),
    ];
    let picked = select_archive_members(&[main_sum], &members);
    assert_eq!(picked, vec![1, 0]);
}

#[test]
fn prefers_first_member_for_duplicate_definition() {
    let main_bytes = obj_with_xref_and_request("foo", "libx.a");
    let main = parse_object(&main_bytes).expect("main parse");
    let main_sum = resolve_object(&main);

    let foo1_obj = parse_object(&obj_with_def("foo")).expect("foo1 parse");
    let foo1_sum = resolve_object(&foo1_obj);
    let foo2_obj = parse_object(&obj_with_def("foo")).expect("foo2 parse");
    let foo2_sum = resolve_object(&foo2_obj);

    let members = vec![
        ("foo1.o".to_string(), foo1_obj, foo1_sum),
        ("foo2.o".to_string(), foo2_obj, foo2_sum),
    ];
    let picked = select_archive_members(&[main_sum], &members);
    assert_eq!(picked, vec![0]);
}

#[test]
fn reports_unresolved_symbols_after_expansion() {
    let main = parse_object(&obj_with_xref_and_request("foo", "libx.a")).expect("main parse");
    let main_sum = resolve_object(&main);
    let inputs = vec!["main.o".to_string()];
    let err = validate_unresolved_symbols(&[main_sum], &inputs, true).expect_err("must fail");
    assert!(err.to_string().contains("未定義シンボル: foo in main.o"));
}

#[test]
fn allows_archive_revisit_when_listed_multiple_times() {
    let uniq = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("time")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("rhlk-linker-test-{uniq}"));
    fs::create_dir_all(&dir).expect("mkdir");

    let lib = dir.join("libx.a");
    let main = dir.join("main.o");
    let ar = make_simple_ar(&[("foo.o", &obj_with_def("foo"))]);
    fs::write(&lib, ar).expect("write lib");
    fs::write(&main, obj_with_xref("foo")).expect("write main");

    let inputs = vec![
        lib.clone(),
        main.clone(),
        lib.clone(),
    ];
    let (_, sums, names) = load_objects_with_requests_paths(&inputs, false).expect("load");
    validate_unresolved_symbols(&sums, &names, true).expect("resolved");
    assert!(names.iter().any(|v| v.ends_with("libx.a(foo.o)")));

    let _ = fs::remove_file(main);
    let _ = fs::remove_file(lib);
    let _ = fs::remove_dir(dir);
}

#[test]
fn allows_archive_revisit_via_multiple_requests() {
    let uniq = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("time")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("rhlk-linker-test-{uniq}"));
    fs::create_dir_all(&dir).expect("mkdir");

    let lib = dir.join("libx.a");
    let main1 = dir.join("main1.o");
    let main2 = dir.join("main2.o");
    let ar = make_simple_ar(&[("foo.o", &obj_with_def("foo"))]);
    fs::write(&lib, ar).expect("write lib");
    fs::write(&main1, obj_with_xref_and_request("dummy", "libx.a")).expect("write main1");
    fs::write(&main2, obj_with_xref_and_request("foo", "libx.a")).expect("write main2");

    let inputs = vec![
        main1.clone(),
        main2.clone(),
    ];
    let (_, sums, names) = load_objects_with_requests_paths(&inputs, false).expect("load");
    let err = validate_unresolved_symbols(&sums, &names, true).expect_err("must have unresolved");
    assert!(!err.to_string().contains("未定義シンボル: foo"));

    let _ = fs::remove_file(main1);
    let _ = fs::remove_file(main2);
    let _ = fs::remove_file(lib);
    let _ = fs::remove_dir(dir);
}

#[test]
fn resolves_map_output_name() {
    let o = resolve_map_output(Some(""), Some(Path::new("out.x")), &[PathBuf::from("in.o")]);
    assert_eq!(o, Some(PathBuf::from("out.map")));
    let i = resolve_map_output(Some(""), None, &[PathBuf::from("src/main.o")]);
    assert_eq!(i, Some(PathBuf::from("src/main.map")));
    let n = resolve_map_output(Some("foo"), None, &[]);
    assert_eq!(n, Some(PathBuf::from("foo.map")));
    let e = resolve_map_output(Some("foo.txt"), None, &[]);
    assert_eq!(e, Some(PathBuf::from("foo.txt")));
}

#[test]
fn resolves_output_path_name() {
    let mut args = Args {
        inputs: vec![PathBuf::from("foo.o")],
        ..Args::default()
    };
    let inputs = vec![PathBuf::from("foo.o")];
    assert_eq!(resolve_output_path(&args, &inputs), PathBuf::from("foo.x"));

    args.format.no_x_ext = true;
    assert_eq!(resolve_output_path(&args, &inputs), PathBuf::from("foo"));

    args.output_flags.opt_an = true;
    assert_eq!(resolve_output_path(&args, &inputs), PathBuf::from("foo.x"));

    args.output = Some(PathBuf::from("bar"));
    assert_eq!(resolve_output_path(&args, &inputs), PathBuf::from("bar"));

    args.format.r_format = true;
    assert_eq!(resolve_output_path(&args, &inputs), PathBuf::from("bar.r"));

    args.output_flags.make_mcs = true;
    assert_eq!(resolve_output_path(&args, &inputs), PathBuf::from("bar.mcs"));
}

#[test]
fn run_writes_map_with_default_name() {
    let uniq = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("time")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("rhlk-linker-test-{uniq}"));
    fs::create_dir_all(&dir).expect("mkdir");
    let input = dir.join("foo.o");
    fs::write(&input, [0x00, 0x00]).expect("write input");

    let args = Args {
        map: Some(String::new()),
        inputs: vec![input],
        ..Args::default()
    };
    run(args).expect("run");
    assert!(dir.join("foo.map").exists());

    let _ = fs::remove_file(dir.join("foo.map"));
    let _ = fs::remove_file(dir.join("foo.o"));
    let _ = fs::remove_dir(dir);
}

#[test]
fn run_writes_map_with_explicit_name_extension_completion() {
    let uniq = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("time")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("rhlk-linker-test-{uniq}"));
    fs::create_dir_all(&dir).expect("mkdir");
    let input = dir.join("foo.o");
    fs::write(&input, [0x00, 0x00]).expect("write input");

    let map_path = dir.join("bar");
    let args = Args {
        map: Some(map_path.to_string_lossy().to_string()),
        inputs: vec![input],
        ..Args::default()
    };
    run(args).expect("run");
    assert!(dir.join("bar.map").exists());

    let _ = fs::remove_file(dir.join("bar.map"));
    let _ = fs::remove_file(dir.join("foo.o"));
    let _ = fs::remove_dir(dir);
}

#[test]
fn rejects_invalid_align_option_value() {
    let args = Args {
        align: Some(3),
        inputs: vec![PathBuf::from("foo.o")],
        ..Args::default()
    };
    let err = run(args).expect_err("must reject invalid align");
    assert!(err.to_string().contains("align size must be power of two"));
}

#[test]
fn injects_define_symbols_as_absolute_xdef() {
    let args = Args {
        defines: vec![DefineArg {
            name: "_FOO".to_string(),
            value: 0x1234,
        }],
        inputs: vec![PathBuf::from("in.o")],
        ..Args::default()
    };
    let mut objects = Vec::new();
    let mut summaries = Vec::new();
    let mut names = Vec::new();
    inject_define_symbols(&args, &mut objects, &mut summaries, &mut names);
    assert_eq!(objects.len(), 1);
    assert_eq!(summaries.len(), 1);
    assert_eq!(names, vec!["*DEFINE*"]);
    assert_eq!(summaries[0].symbols.len(), 1);
    assert_eq!(summaries[0].symbols[0].name, b"_FOO".to_vec());
    assert_eq!(summaries[0].symbols[0].value, 0x1234);
}

#[test]
fn injects_section_info_system_object() {
    let mut objects = Vec::new();
    let mut summaries = Vec::new();
    let mut names = Vec::new();
    inject_section_info_object(&mut objects, &mut summaries, &mut names);
    assert_eq!(objects.len(), 1);
    assert_eq!(summaries.len(), 1);
    assert_eq!(names, vec!["*SYSTEM*"]);
    assert!(summaries[0]
        .symbols
        .iter()
        .any(|s| s.name == b"___size_info" && s.section == SectionKind::Data));
    assert!(summaries[0]
        .symbols
        .iter()
        .any(|s| s.name == b"___rsize" && s.section == SectionKind::Abs));
}

#[test]
fn updates_section_info_rsize_symbol_from_layout_totals() {
    let mut objects = Vec::new();
    let mut summaries = Vec::new();
    let mut names = Vec::new();
    inject_section_info_object(&mut objects, &mut summaries, &mut names);
    let obj = ObjectFile {
        commands: vec![
            Command::Header {
                section: 0x05,
                size: 3,
                name: b"rdata".to_vec(),
            },
            Command::ChangeSection { section: 0x05 },
            Command::RawData(vec![0xaa, 0xbb]),
            Command::DefineSpace { size: 1 },
            Command::End,
        ],
        scd_tail: Vec::new(),
    };
    let sum = resolve_object(&obj);
    objects.push(obj);
    summaries.push(sum);
    let layout = plan_layout(&summaries);
    update_section_info_rsize(&mut summaries, &layout);
    let rsize = summaries[0]
        .symbols
        .iter()
        .find(|s| s.name == b"___rsize")
        .map(|s| s.value)
        .expect("___rsize");
    assert_eq!(rsize, 4);
}
