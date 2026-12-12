use std::collections::BTreeSet;

pub fn linked_packs() -> BTreeSet<String> {
    let mut names = BTreeSet::from(["kg".to_owned()]);
    for (name, enabled) in [
        ("gtd", cfg!(feature = "pack-gtd")),
        ("memory", cfg!(feature = "pack-memory")),
        ("brain", cfg!(feature = "pack-brain")),
        ("comm", cfg!(feature = "pack-comm")),
        ("schedule", cfg!(feature = "pack-schedule")),
        ("code", cfg!(feature = "pack-code")),
        ("knowledge", cfg!(feature = "pack-knowledge")),
        ("session", cfg!(feature = "pack-session")),
        ("tool", cfg!(feature = "pack-tool")),
        ("exec", cfg!(feature = "pack-exec")),
        ("git", cfg!(feature = "pack-git")),
        ("blob", cfg!(feature = "pack-blob")),
        ("workspace", cfg!(feature = "pack-workspace")),
        ("charter", cfg!(feature = "pack-charter")),
        ("forms", cfg!(feature = "pack-forms")),
        ("operation", cfg!(feature = "pack-operation")),
        ("projects", cfg!(feature = "pack-projects")),
        ("agent", cfg!(feature = "pack-agent")),
        ("web", cfg!(feature = "pack-web")),
        ("telemetry", cfg!(feature = "pack-telemetry")),
        ("moodboard", cfg!(feature = "pack-moodboard")),
        ("formal", cfg!(feature = "pack-formal")),
    ] {
        if enabled {
            names.insert(name.to_owned());
        }
    }
    names
}
