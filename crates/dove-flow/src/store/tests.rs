use std::sync::atomic::{AtomicU32, Ordering};

use super::*;
use crate::{FORMAT, parse, to_json};

const REVERSE: &str = include_str!("../../tests/fixtures/reverse-engineering.dove-flow");
const RESEARCH: &str = include_str!("../../tests/fixtures/research-build.dove-flow");

/// A fresh folder under the system temp dir, removed on drop.
struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "dove-flow-store-{}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
            SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        Temp(dir)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn reverse() -> Flow {
    parse(REVERSE).unwrap()
}

#[test]
fn save_bumps_rev_writes_the_format_and_loads_back() {
    let temp = Temp::new();
    let store = FlowStore::open(&temp.0);
    let mut flow = reverse();
    store.save(&mut flow).unwrap();
    assert_eq!(flow.rev, 8);
    store.save(&mut flow).unwrap();
    assert_eq!(flow.rev, 9);
    assert_eq!(store.load(&flow.id).unwrap(), flow);
    let path = store.path(&flow.id).unwrap();
    assert_eq!(path, temp.0.join("flows").join(format!("{}.dove-flow", flow.id)));
    let text = fs::read_to_string(&path).unwrap();
    assert_eq!(text, to_json(&flow));
    assert!(text.starts_with(&format!("{{\n  \"format\": \"{FORMAT}\",\n  \"version\": 1,")));
    // Nothing but the file is left behind.
    let names: Vec<String> = fs::read_dir(store.dir()).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    assert_eq!(names, [format!("{}.dove-flow", flow.id)]);
}

#[test]
fn a_flow_without_an_id_gets_one_and_the_builtin_has_no_file() {
    let temp = Temp::new();
    let store = FlowStore::open(&temp.0);
    let mut flow = reverse();
    flow.id = FlowId::default();
    store.save(&mut flow).unwrap();
    assert_eq!(flow.id.as_str().len(), 36, "a uuid: {}", flow.id);
    assert_eq!(&flow.id.as_str()[14..15], "7", "uuid v7: {}", flow.id);

    let mut builtin = reverse();
    builtin.id = FlowId::new(BUILTIN_ID);
    let error = store.save(&mut builtin).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    assert_eq!(builtin.rev, 7, "a refused save doesn't bump rev");
    assert_eq!(store.load(&FlowId::new(BUILTIN_ID)), Err(LoadError::Io("the built-in flow has no file".into())));

    let mut off = reverse();
    off.id = FlowId::new(OFF_ID);
    let error = store.save(&mut off).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    assert_eq!(off.rev, 7, "a refused off save doesn't bump rev");
    assert_eq!(store.load(&FlowId::new(OFF_ID)), Err(LoadError::Io("no flow has no file".into())));
    assert!(store.path(&FlowId::new(OFF_ID)).is_none());
    // Even if a user drops an `off.dove-flow` file on disk, list() ignores it so it cannot collide with OFF_ID.
    fs::create_dir_all(store.dir()).unwrap();
    fs::write(store.dir().join(format!("{OFF_ID}.{EXTENSION}")), REVERSE).unwrap();
    assert!(store.list().iter().all(|item| item.id.as_str() != OFF_ID));

    assert!(store.path(&FlowId::new("../escape")).is_none());
    assert!(store.load(&FlowId::new("..\\escape")).is_err());
}

#[test]
fn off_id_resolves_as_project_and_global_default_without_disk_file() {
    let temp = Temp::new();
    let (main, _) = repository(&temp);
    let other = temp.0.join("Other");
    fs::create_dir_all(&other).unwrap();
    let store = FlowStore::open(&temp.0.join("agent"));
    let off = FlowId::new(OFF_ID);
    let builtin = FlowId::new(BUILTIN_ID);

    // Project default = off
    store.set_project_default(&project_key(&main), &off).unwrap();
    assert_eq!(store.resolve(&main), (Some(off.clone()), MappedBy::Project));
    assert_eq!(store.resolve(&other), (None, MappedBy::Builtin));

    // Global default = off (clears redundant project override when matching global)
    store.set_global_default(&off, Some(&project_key(&main))).unwrap();
    assert_eq!(store.index().project_override(&project_key(&main)), None);
    assert_eq!(store.resolve(&main), (Some(off.clone()), MappedBy::Default));
    assert_eq!(store.resolve(&other), (Some(off.clone()), MappedBy::Default));

    // Project can still pin back to Default team while global is off
    store.set_project_default(&project_key(&other), &builtin).unwrap();
    assert_eq!(store.resolve(&other), (Some(builtin.clone()), MappedBy::Project));
    assert_eq!(store.resolve(&main), (Some(off), MappedBy::Default));
}

#[test]
fn a_crash_between_write_and_rename_leaves_the_old_file() {
    let temp = Temp::new();
    let store = FlowStore::open(&temp.0);
    let mut flow = reverse();
    store.save(&mut flow).unwrap();
    let path = store.path(&flow.id).unwrap();
    let before = fs::read_to_string(&path).unwrap();

    // The process dies after writing the new text, before the rename.
    let mut edited = flow.clone();
    edited.name = "Edited".into();
    let temp_file = write_temp(&path, to_json(&edited).as_bytes()).unwrap();
    assert!(temp_file.exists());
    assert_eq!(temp_file.parent(), path.parent());

    assert_eq!(fs::read_to_string(&path).unwrap(), before);
    assert_eq!(store.load(&flow.id).unwrap(), flow);
    // The leftover isn't a flow.
    assert_eq!(store.flows().len(), 1);
    // The next save goes through.
    store.save(&mut edited).unwrap();
    assert_eq!(store.load(&flow.id).unwrap().name, "Edited");
}

#[test]
fn write_atomic_replaces_an_existing_file() {
    let temp = Temp::new();
    let path = temp.0.join("deeper").join("file.json");
    write_atomic(&path, b"one").unwrap();
    write_atomic(&path, b"two").unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "two");
    assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
}

#[test]
fn the_file_name_is_the_flow_id() {
    let temp = Temp::new();
    let store = FlowStore::open(&temp.0);
    fs::create_dir_all(store.dir()).unwrap();
    fs::write(store.dir().join("copied.dove-flow"), REVERSE).unwrap();
    assert_eq!(store.load(&FlowId::new("copied")).unwrap().id.as_str(), "copied");
}

#[test]
fn newer_and_damaged_files_dont_load() {
    let temp = Temp::new();
    let store = FlowStore::open(&temp.0);
    fs::create_dir_all(store.dir()).unwrap();
    fs::write(store.dir().join("newer.dove-flow"), REVERSE.replacen("\"version\": 1", "\"version\": 3", 1)).unwrap();
    fs::write(store.dir().join("damaged.dove-flow"), "{").unwrap();
    assert_eq!(store.load(&FlowId::new("newer")), Err(LoadError::Newer { version: 3 }));
    assert!(matches!(store.load(&FlowId::new("damaged")), Err(LoadError::Json(_))));
    assert!(matches!(store.load(&FlowId::new("missing")), Err(LoadError::Io(_))));
    assert!(store.flows().is_empty());
}

#[test]
fn delete_moves_to_the_trash_and_unmaps_only_that_flow() {
    let temp = Temp::new();
    let store = FlowStore::open(&temp.0);
    let mut flow = reverse();
    store.save(&mut flow).unwrap();
    let mut other = parse(RESEARCH).unwrap();
    store.save(&mut other).unwrap();
    store.set_project("c:/code/kestrel", Some(&flow.id)).unwrap();
    store.set_project("c:/code/dove", Some(&other.id)).unwrap();
    store.set_project("c:/code/plain", Some(&FlowId::new(BUILTIN_ID))).unwrap();
    store.set_default(Some(&flow.id)).unwrap();

    store.delete(&flow.id).unwrap();
    assert!(!store.path(&flow.id).unwrap().exists());
    let trashed = store.dir().join("trash").join(format!("{}.dove-flow", flow.id));
    assert!(trashed.exists());
    let index = store.index();
    assert_eq!(index.default, None);
    assert_eq!(
        index.projects,
        BTreeMap::from([("c:/code/dove".to_owned(), other.id.clone()), ("c:/code/plain".to_owned(), FlowId::new(BUILTIN_ID)),])
    );
    assert_eq!(store.flows().len(), 1);

    // Undo.
    assert_eq!(store.restore(&flow.id).unwrap(), flow);
    assert!(!trashed.exists());

    // Kept 30 days from the delete, then purged.
    store.delete(&flow.id).unwrap();
    store.purge_trash(SystemTime::now() + Duration::from_secs(29 * 24 * 3600));
    assert!(trashed.exists());
    store.purge_trash(SystemTime::now() + Duration::from_secs(31 * 24 * 3600));
    assert!(!trashed.exists());
}

#[test]
fn import_gives_a_new_id_and_a_free_name() {
    let temp = Temp::new();
    let store = FlowStore::open(&temp.0);
    let mut flow = reverse();
    store.save(&mut flow).unwrap();
    let file = temp.0.join("shared.dove-flow");
    store.export(&flow.id, &file).unwrap();
    assert_eq!(parse(&fs::read_to_string(&file).unwrap()).unwrap(), flow);

    let first = store.import(&file).unwrap();
    assert_ne!(first.id, flow.id);
    assert_eq!((first.name.as_str(), first.rev), ("Reverse engineering (2)", 1));
    assert_eq!(store.load(&first.id).unwrap(), first);
    let second = store.import(&file).unwrap();
    assert_eq!(second.name, "Reverse engineering (3)");
    // Importing a copy of a copy counts on from the base name.
    let copy = temp.0.join("copy.dove-flow");
    store.export(&first.id, &copy).unwrap();
    assert_eq!(store.import(&copy).unwrap().name, "Reverse engineering (4)");
    // Names compare without case.
    let mut lower = reverse();
    lower.name = "reverse ENGINEERING".into();
    assert_eq!(store.create(lower).unwrap().name, "reverse ENGINEERING (5)");

    assert_eq!(
        store.import(&temp.0.join("missing.dove-flow")).map(|_| ()).unwrap_err().to_string().split(':').next(),
        Some("Can't read the flow")
    );
    fs::write(&copy, "{\"format\":\"other\",\"version\":1}").unwrap();
    assert_eq!(store.import(&copy), Err(LoadError::NotAFlow));
}

#[test]
fn create_starts_a_flow_from_a_template() {
    let temp = Temp::new();
    let store = FlowStore::open(&temp.0);
    let mut template = reverse();
    template.id = FlowId::default();
    template.rev = 0;
    let made = store.create(template.clone()).unwrap();
    assert_eq!((made.rev, made.name.as_str()), (1, "Reverse engineering"));
    assert_eq!(store.load(&made.id).unwrap(), made);
    let again = store.create(template).unwrap();
    assert_ne!(again.id, made.id);
    assert_eq!(again.name, "Reverse engineering (2)");
}

#[test]
fn counters_strip_only_a_trailing_number() {
    assert_eq!(strip_counter("Flow (2)"), "Flow");
    assert_eq!(strip_counter("Flow (12)"), "Flow");
    assert_eq!(strip_counter("Flow (two)"), "Flow (two)");
    assert_eq!(strip_counter("Flow ()"), "Flow ()");
    assert_eq!(strip_counter("Flow"), "Flow");
    assert_eq!(strip_counter("(3)"), "(3)");
}

#[test]
fn the_index_is_empty_when_missing_or_damaged() {
    let temp = Temp::new();
    let store = FlowStore::open(&temp.0);
    assert_eq!(store.index(), Index::default());
    fs::create_dir_all(store.dir()).unwrap();
    fs::write(store.dir().join("index.json"), "not json").unwrap();
    assert_eq!(store.index(), Index::default());
    fs::write(store.dir().join("index.json"), r#"{"format":"something-else","version":1,"default":"x"}"#).unwrap();
    assert_eq!(store.index(), Index::default());
    // A damaged index is replaced on the next write.
    store.set_default(Some(&FlowId::new("a"))).unwrap();
    assert_eq!(store.index().default, Some(FlowId::new("a")));
}

#[test]
fn the_index_writes_its_format_and_keeps_what_a_newer_dove_wrote() {
    let temp = Temp::new();
    let store = FlowStore::open(&temp.0);
    store.set_project("c:/code/dove", Some(&FlowId::new("f1"))).unwrap();
    store.set_default(Some(&FlowId::new("f2"))).unwrap();
    let written: Json = serde_json::from_str(&fs::read_to_string(store.dir().join("index.json")).unwrap()).unwrap();
    assert_eq!(
        written,
        serde_json::json!({
            "format": "dove-flow-index", "version": 1, "default": "f2",
            "projects": { "c:/code/dove": "f1" }
        })
    );

    let newer = serde_json::json!({
        "format": "dove-flow-index", "version": 3, "default": null,
        "projects": { "c:/code/dove": "f1" }, "chats": { "s1": "f9" }
    });
    fs::write(store.dir().join("index.json"), newer.to_string()).unwrap();
    assert_eq!(store.index().projects.len(), 1);
    store.set_project("c:/code/kestrel", Some(&FlowId::new("f3"))).unwrap();
    let written: Json = serde_json::from_str(&fs::read_to_string(store.dir().join("index.json")).unwrap()).unwrap();
    assert_eq!(written["version"], 3);
    assert_eq!(written["chats"], serde_json::json!({ "s1": "f9" }));
    assert_eq!(written["projects"], serde_json::json!({ "c:/code/dove": "f1", "c:/code/kestrel": "f3" }));

    store.set_project("c:/code/dove", None).unwrap();
    assert_eq!(store.index().projects, BTreeMap::from([("c:/code/kestrel".to_owned(), FlowId::new("f3"))]));
}

/// A repository with a linked worktree, as git lays them out.
fn repository(temp: &Temp) -> (PathBuf, PathBuf) {
    let main = temp.0.join("Code").join("Dove");
    let worktree = temp.0.join("Code").join("dove-feature");
    let admin = main.join(".git").join("worktrees").join("dove-feature");
    fs::create_dir_all(&admin).unwrap();
    fs::create_dir_all(main.join("crates").join("app")).unwrap();
    fs::create_dir_all(worktree.join("crates")).unwrap();
    fs::write(admin.join("commondir"), "../..\n").unwrap();
    fs::write(admin.join("gitdir"), format!("{}\n", worktree.join(".git").display())).unwrap();
    fs::write(worktree.join(".git"), format!("gitdir: {}\n", admin.display())).unwrap();
    (main, worktree)
}

#[test]
fn a_project_key_is_its_repository_root_from_a_subfolder_or_another_worktree() {
    let temp = Temp::new();
    let (main, worktree) = repository(&temp);
    let key = project_key(&main);
    assert_eq!(project_key(&main.join("crates").join("app")), key);
    assert_eq!(project_key(&worktree), key);
    assert_eq!(project_key(&worktree.join("crates")), key);
    assert_eq!(project_key(&main.join("crates").join("..").join("crates").join(".")), key);
    assert!(!key.contains('\\'), "{key}");
    assert!(!key.ends_with('/'), "{key}");
    let expected = main.to_string_lossy().replace('\\', "/");
    if dove_os::paths::DRIVES {
        assert_eq!(key, expected.to_lowercase());
        assert_eq!(project_key(Path::new("C:\\Users\\Me\\Plain\\")), "c:/users/me/plain");
        assert_eq!(project_key(Path::new("C:\\")), "c:/");
    } else if dove_os::paths::is_case_insensitive(&main) {
        assert_eq!(key, expected.to_lowercase());
    } else {
        assert_eq!(key, expected);
    }
}

#[test]
fn a_folder_outside_git_is_its_own_key() {
    let temp = Temp::new();
    let plain = temp.0.join("Plain").join("Sub");
    fs::create_dir_all(&plain).unwrap();
    assert_ne!(project_key(&plain), project_key(&temp.0.join("Plain")));
    // A worktree whose `.git` file points at a submodule's git dir (no
    // `commondir` leading to a `.git`) is its own project.
    let sub = temp.0.join("Sub");
    let modules = temp.0.join("super").join(".git").join("modules").join("sub");
    fs::create_dir_all(&modules).unwrap();
    fs::create_dir_all(&sub).unwrap();
    fs::write(sub.join(".git"), format!("gitdir: {}", modules.display())).unwrap();
    assert_eq!(project_key(&sub.join("x")), project_key(&sub));
    assert_eq!(project_key(&sub), key_text(&sub));
}

#[test]
fn resolve_takes_the_project_then_the_default_then_the_builtin() {
    let temp = Temp::new();
    let (main, worktree) = repository(&temp);
    let other = temp.0.join("Other");
    fs::create_dir_all(&other).unwrap();
    let store = FlowStore::open(&temp.0.join("agent"));
    assert_eq!(store.resolve(&main), (None, MappedBy::Builtin));

    store.set_default(Some(&FlowId::new("personal"))).unwrap();
    assert_eq!(store.resolve(&main), (Some(FlowId::new("personal")), MappedBy::Default));

    store.set_project(&project_key(&main.join("crates")), Some(&FlowId::new("big"))).unwrap();
    for cwd in [main.clone(), main.join("crates").join("app"), worktree.clone(), worktree.join("crates")] {
        assert_eq!(store.resolve(&cwd), (Some(FlowId::new("big")), MappedBy::Project), "{}", cwd.display());
    }
    assert_eq!(store.resolve(&other), (Some(FlowId::new("personal")), MappedBy::Default));

    // "Flock (default)" chosen for one project while other projects use a saved flow.
    store.set_project(&project_key(&other), Some(&FlowId::new(BUILTIN_ID))).unwrap();
    assert_eq!(store.resolve(&other), (Some(FlowId::new(BUILTIN_ID)), MappedBy::Project));
    store.set_default(None).unwrap();
    store.set_project(&project_key(&main), None).unwrap();
    assert_eq!(store.resolve(&main), (None, MappedBy::Builtin));
}

#[test]
fn set_project_default_and_set_global_default_avoid_stale_pins_and_reject_project_refs_globally() {
    let temp = Temp::new();
    let store = FlowStore::open(&temp.0.join("agent"));
    let project_a = "c:/code/alpha";
    let project_b = "c:/code/beta";
    let builtin = FlowId::new(BUILTIN_ID);
    let flow_a = FlowId::new("flow-a");
    let flow_b = FlowId::new("flow-b");
    let proj_flow = FlowId::new("project:team");

    // Setting a project default to the built-in when global is already built-in leaves no stale pin.
    store.set_project_default(project_a, &builtin).unwrap();
    assert_eq!(store.index().project_override(project_a), None);
    assert_eq!(store.index().effective_for(Some(project_a)), builtin);

    // Setting a custom flow for project A writes a project override; switching back to built-in clears it.
    store.set_project_default(project_a, &flow_a).unwrap();
    assert_eq!(store.index().project_override(project_a), Some(&flow_a));
    assert_eq!(store.index().effective_for(Some(project_a)), flow_a);
    assert_eq!(store.index().effective_for(Some(project_b)), builtin);
    store.set_project_default(project_a, &builtin).unwrap();
    assert_eq!(store.index().project_override(project_a), None);

    // Setting a global default applies everywhere; pinning project A back to built-in keeps an explicit override.
    store.set_global_default(&flow_a, None).unwrap();
    assert_eq!(store.index().effective_default(), flow_a);
    assert_eq!(store.index().effective_for(Some(project_a)), flow_a);
    store.set_project_default(project_a, &builtin).unwrap();
    assert_eq!(store.index().project_override(project_a), Some(&builtin));
    assert_eq!(store.index().effective_for(Some(project_a)), builtin);

    // Project B pinned to its own project flow stays intact when project A switches global default with clear_project.
    store.set_project_default(project_b, &proj_flow).unwrap();
    store.set_global_default(&flow_b, Some(project_a)).unwrap();
    assert_eq!(store.index().effective_default(), flow_b);
    assert_eq!(store.index().project_override(project_a), None);
    assert_eq!(store.index().effective_for(Some(project_a)), flow_b);
    assert_eq!(store.index().project_override(project_b), Some(&proj_flow));

    // Resetting global default to built-in clears index.default.
    store.set_global_default(&builtin, None).unwrap();
    assert_eq!(store.index().default, None);
    assert_eq!(store.index().effective_default(), builtin);

    // Project-scoped flows cannot be set as the global default.
    let err = store.set_global_default(&proj_flow, None).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

    // Empty and malformed project references are rejected.
    for bad in ["", "   ", "project:", "project:../bad"] {
        let bad = FlowId::new(bad);
        assert_eq!(store.set_global_default(&bad, None).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert_eq!(store.set_project_default(project_a, &bad).unwrap_err().kind(), io::ErrorKind::InvalidInput);
    }
}

#[test]
fn describe_outlines_the_agents_in_the_order_work_reaches_them() {
    assert_eq!(describe(&reverse()), "Orchestrator → C++ Agent ×3, IDA Agent ×2 → Summarizer ×12");
    assert_eq!(describe(&parse(RESEARCH).unwrap()), "Research swarm, Build swarm → Synthesizer");
}

#[test]
fn list_summarizes_every_saved_flow_by_name() {
    let temp = Temp::new();
    let store = FlowStore::open(&temp.0);
    assert!(store.list().is_empty());
    let mut research = parse(RESEARCH).unwrap();
    store.save(&mut research).unwrap();
    let mut broken = reverse();
    broken.name = "a broken one".into();
    broken.summary.clear();
    broken.graph.nodes.retain(|node| !matches!(node.kind, NodeKind::OnPrompt));
    let broken = store.create(broken).unwrap();
    store.set_project("c:/code/plain", Some(&FlowId::new(BUILTIN_ID))).unwrap();
    let list = store.list();
    let names: Vec<&str> = list.iter().map(|flow| flow.name.as_str()).collect();
    assert_eq!(names, ["a broken one", "Research + build"], "by name, without case; the built-in has no file");
    assert!(list.iter().all(|flow| flow.unavailable.is_none()));
    let first = &list[0];
    assert_eq!(first.id, broken.id);
    assert_eq!(first.summary, "Orchestrator → C++ Agent ×3, IDA Agent ×2 → Summarizer ×12", "made from the graph");
    assert!(first.errors > 0);
    assert_eq!((first.agents, first.swarms, first.budget, first.rev), (4, 0, Some(10.0), 1));
    assert_eq!(first.path, store.path(&broken.id).unwrap());
    let second = &list[1];
    assert_eq!((second.agents, second.swarms, second.errors, second.rev), (7, 2, 0, 4));
    assert_eq!(second.summary, "Two swarms: researchers feed a build team; a synthesizer merges both.");
}

#[test]
fn list_shows_files_that_dont_open_and_they_can_still_be_exported_and_deleted() {
    let temp = Temp::new();
    let store = FlowStore::open(&temp.0);
    let mut good = reverse();
    store.save(&mut good).unwrap();
    let newer = REVERSE.replacen("\"version\": 1", "\"version\": 3", 1).replacen(
        "\"name\": \"Reverse engineering\"",
        "\"name\": \"From the future\"",
        1,
    );
    fs::write(store.dir().join("newer.dove-flow"), &newer).unwrap();
    fs::write(store.dir().join("damaged.dove-flow"), "{\"format\": \"dove-flow\", \"name\": ").unwrap();
    fs::write(store.dir().join("foreign.dove-flow"), "{\"format\": \"something\", \"version\": 1, \"name\": \"Not ours\"}").unwrap();
    // A flow a user copied in under a plain file name is one of theirs.
    fs::write(store.dir().join("My copy.dove-flow"), REVERSE.replacen("\"name\": \"Reverse engineering\"", "\"name\": \"My copy\"", 1))
        .unwrap();
    // Not flow files: other extensions, the index, a temp file.
    fs::write(store.dir().join("notes.txt"), "x").unwrap();
    store.set_default(Some(&good.id)).unwrap();
    write_temp(&store.path(&good.id).unwrap(), b"half").unwrap();

    let list = store.list();
    let rows: Vec<(&str, &str, Option<&LoadError>)> =
        list.iter().map(|flow| (flow.id.as_str(), flow.name.as_str(), flow.unavailable.as_ref())).collect();
    assert_eq!(
        rows,
        [
            ("damaged", "damaged", Some(&LoadError::Json("EOF while parsing a value at line 1 column 32".into()))),
            ("newer", "From the future", Some(&LoadError::Newer { version: 3 })),
            ("My copy", "My copy", None),
            ("foreign", "Not ours", Some(&LoadError::NotAFlow)),
            (good.id.as_str(), "Reverse engineering", None),
        ]
    );
    let newer_row = &list[1];
    assert_eq!((newer_row.rev, newer_row.agents, newer_row.errors), (7, 0, 0));
    assert_eq!(newer_row.path, store.dir().join("newer.dove-flow"));
    assert_eq!(
        newer_row.unavailable.as_ref().unwrap().to_string(),
        "This flow was made by a newer dove (format 3). Update dove to open it."
    );
    assert_eq!(store.load(&FlowId::new("My copy")).unwrap().name, "My copy");

    // Export copies what doesn't open as it is; delete trashes it.
    let out = temp.0.join("out.dove-flow");
    store.export(&FlowId::new("newer"), &out).unwrap();
    assert_eq!(fs::read_to_string(&out).unwrap(), newer);
    assert!(matches!(store.export(&FlowId::new("missing"), &out), Err(LoadError::Io(_))));
    store.delete(&FlowId::new("newer")).unwrap();
    assert!(store.dir().join("trash").join("newer.dove-flow").exists());
    assert_eq!(store.list().len(), 4);
}

/// A new flow tried before its first save keeps the id it ran under when
/// saved, so its runs open it; one without an id, or with a taken one, gets
/// a new id.
#[test]
fn a_new_flow_saves_under_the_id_its_runs_have() {
    let temp = Temp::new();
    let store = FlowStore::open(&temp.0);
    let mut draft = reverse();
    draft.id = new_id();
    assert_eq!(store.locate(None, &draft.id), Whereabouts::Unsaved);
    let saved = store.save_new(draft.clone()).unwrap();
    assert_eq!(saved.id, draft.id);
    assert_eq!(store.locate(None, &draft.id), Whereabouts::User);

    let again = store.save_new(draft.clone()).unwrap();
    assert_ne!(again.id, draft.id, "the id is taken");
    assert_eq!(again.name, "Reverse engineering (2)");
    draft.id = FlowId::default();
    let unnamed = store.save_new(draft).unwrap();
    assert!(!unnamed.id.as_str().is_empty());
    assert_eq!(store.locate(None, &FlowId::default()), Whereabouts::Unsaved);
}

/// A deleted flow of yours is known as deleted, from the trash or, once the
/// trash let it go, from its Versions.
#[test]
fn a_deleted_flow_is_located_as_deleted() {
    let temp = Temp::new();
    let store = FlowStore::open(&temp.0);
    let flow = store.create(reverse()).unwrap();
    store.delete(&flow.id).unwrap();
    assert_eq!(store.locate(None, &flow.id), Whereabouts::Deleted { project: false });
    fs::remove_dir_all(store.dir().join("trash")).unwrap();
    assert_eq!(store.locate(None, &flow.id), Whereabouts::Deleted { project: false });
    // Brought back from a run: under its own id again.
    assert_eq!(store.save_new(flow.clone()).unwrap().id, flow.id);
    assert_eq!(store.locate(None, &flow.id), Whereabouts::User);
}

/// A project's flow is found by the id its file holds, under a new file
/// name too; deleted, its Versions remember it was there.
#[test]
fn a_project_flow_is_located_by_its_id() {
    let temp = Temp::new();
    let store = FlowStore::open(&temp.0.join("agent"));
    let root = temp.0.join("project");
    let path = crate::project::create(&root, &reverse()).unwrap();
    let id = crate::project::read(&path).unwrap().id;
    assert_eq!(store.locate(Some(&root), &id), Whereabouts::Project(path.clone()));
    assert_eq!(store.locate(None, &id), Whereabouts::Unsaved, "another project open");
    let renamed = path.with_file_name("renamed.json");
    fs::rename(&path, &renamed).unwrap();
    assert_eq!(store.locate(Some(&root), &id), Whereabouts::Project(renamed.clone()));
    crate::project::delete(&renamed).unwrap();
    assert_eq!(store.locate(Some(&root), &id), Whereabouts::Deleted { project: true });

    // A new flow saved into the project keeps its id.
    let mut draft = reverse();
    draft.id = new_id();
    let adopted = crate::project::adopt(&root, &draft).unwrap();
    assert_eq!(store.locate(Some(&root), &draft.id), Whereabouts::Project(adopted));
}
