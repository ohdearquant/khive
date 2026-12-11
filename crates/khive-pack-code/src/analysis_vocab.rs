use khive_types::{HandlerDef, IdResolutionMode, ParamDef, VerbCategory, Visibility};

const DB: ParamDef = ParamDef {
    name: "db", param_type: "string", required: true,
    description: "Absolute plain path to an existing dedicated rollback-mode code map. Production databases are refused; no file creation or migrations.",
    resolution_mode: IdResolutionMode::NotApplicable,
};

pub(crate) const COUPLING: HandlerDef = HandlerDef {
    name: "code.coupling",
    description: "Rank live module edge degrees or distinct project dependency neighbors in one dedicated code map.",
    visibility: Visibility::Verb,
    category: VerbCategory::Assertive,
    params: &[
        DB,
        ParamDef { name: "level", param_type: "string", required: false, description: "module (default) or project.", resolution_mode: IdResolutionMode::NotApplicable },
        ParamDef { name: "top_n", param_type: "integer", required: false, description: "Maximum ranked rows: 1..=500, default 50.", resolution_mode: IdResolutionMode::NotApplicable },
    ],
};

pub(crate) const HEALTH: HandlerDef = HandlerDef {
    name: "code.health",
    description: "Read one coherent map snapshot: live kind/relation counts, module coupling, zero-incoming candidates and cyclic components.",
    visibility: Visibility::Verb,
    category: VerbCategory::Assertive,
    params: &[
        DB,
        ParamDef { name: "top_n", param_type: "integer", required: false, description: "Maximum module coupling outliers: 1..=100, default 10.", resolution_mode: IdResolutionMode::NotApplicable },
    ],
};

pub(crate) const CYCLES: HandlerDef = HandlerDef {
    name: "code.cycles",
    description: "Read cyclic module components, including self-loops, with full sizes and bounded deterministic members.",
    visibility: Visibility::Verb,
    category: VerbCategory::Assertive,
    params: &[
        DB,
        ParamDef { name: "limit", param_type: "integer", required: false, description: "Maximum components: 1..=100, default 20.", resolution_mode: IdResolutionMode::NotApplicable },
        ParamDef { name: "max_members", param_type: "integer", required: false, description: "Maximum members per component: 1..=1000, default 100; full member_count is retained.", resolution_mode: IdResolutionMode::NotApplicable },
    ],
};
