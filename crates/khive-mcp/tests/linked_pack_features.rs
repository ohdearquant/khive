use khive_mcp as _;
use khive_runtime::PackRegistry;

#[test]
fn linked_packs_follow_the_selected_features() {
    let names = PackRegistry::discovered_names();
    assert!(names.contains(&"kg"));
    for (name, enabled) in [
        ("gtd", cfg!(feature = "pack-gtd")),
        ("memory", cfg!(feature = "pack-memory")),
        ("brain", cfg!(feature = "pack-brain")),
        ("comm", cfg!(feature = "pack-comm")),
        ("schedule", cfg!(feature = "pack-schedule")),
        ("knowledge", cfg!(feature = "pack-knowledge")),
        ("session", cfg!(feature = "pack-session")),
        ("tool", cfg!(feature = "pack-tool")),
        ("exec", cfg!(feature = "pack-exec")),
        ("git", cfg!(feature = "pack-git")),
        ("code", cfg!(feature = "pack-code")),
        ("workspace", cfg!(feature = "pack-workspace")),
        ("blob", cfg!(feature = "pack-blob")),
        ("charter", cfg!(feature = "pack-charter")),
        ("forms", cfg!(feature = "pack-forms")),
        ("operation", cfg!(feature = "pack-operation")),
        ("projects", cfg!(feature = "pack-projects")),
        ("agent", cfg!(feature = "pack-agent")),
        ("web", cfg!(feature = "pack-web")),
        ("telemetry", cfg!(feature = "pack-telemetry")),
        ("moodboard", cfg!(feature = "pack-moodboard")),
    ] {
        assert_eq!(names.contains(&name), enabled, "linked pack {name}");
    }
    let selected: Vec<String> = names.into_iter().map(str::to_owned).collect();
    PackRegistry::validate_pack_selection(&selected).expect("linked pack dependencies");
}
