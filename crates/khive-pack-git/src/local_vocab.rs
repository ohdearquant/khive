//! Local object operations and receipt discovery.

use khive_types::{HandlerDef, IdResolutionMode, ParamDef, VerbCategory, Visibility};

const fn param(name: &'static str, required: bool, description: &'static str) -> ParamDef {
    ParamDef {
        name,
        param_type: "string",
        required,
        description,
        resolution_mode: IdResolutionMode::NotApplicable,
    }
}

pub(crate) const BRANCH: ParamDef = param("branch", false, "Target branch; required for a tree commit. Its head must equal expected_head at the atomic ref update.");
pub(crate) const TREE: ParamDef = param("tree", false, "Complete khive-tree/v1 manifest reference. Mutually exclusive with paths; author, actor and credential overrides are refused.");
pub(crate) const EXPECTED_HEAD: ParamDef = param("expected_head", false, "Required 40-hex parent SHA for a tree commit. Null is refused. Ref update compares the current head atomically against this value.");
pub(crate) const MERGE_PARENT: ParamDef = param("merge_parent", false, "Optional 40-hex second parent for a tree commit that takes in another line of history; the tree is the caller's resolved result. It must be an existing commit, the current tip of a remote-tracking ref (refs/remotes/*), and not already in expected_head's history. expected_head stays the first parent. Null is refused.");
pub(crate) const SESSION: ParamDef = param(
    "session_id",
    false,
    "Optional session label copied to the durable receipt.",
);
pub(crate) const EXPECTED: ParamDef = param("expected", false, "Optional 40-hex SHA that from must resolve to. Null is refused. The new branch must not exist regardless of this parameter.");
pub(crate) const UPDATE_REF: HandlerDef = HandlerDef {
    name: "git.update_ref",
    description: "Move an existing branch to an existing commit with an exact expected-head compare. Fast-forward moves are required by default; symbolic refs and stale expected heads refuse. Returns the previous and new commit ids, fast_forward, and receipt_id.",
    visibility: Visibility::Verb,
    category: VerbCategory::Commissive,
    params: &[
        REPO,
        param("branch", true, "Existing branch to move; the configured git-write branch allowlist applies."),
        param("to", true, "Full 40-hex object id of an existing commit. Refs, tags, trees, unknown ids and the zero object id refuse."),
        param("expected", true, "Required exact 40-hex current branch head. Omission and null refuse."),
        ParamDef {
            name: "require_fast_forward",
            param_type: "boolean",
            required: false,
            description: "Require the current head to be an ancestor of to; defaults to true.",
            resolution_mode: IdResolutionMode::NotApplicable,
        },
        param("reason", false, "Optional operator note stored with the receipt."),
        SESSION,
    ],
};
pub(crate) const BRANCH_DELETE: HandlerDef = HandlerDef {
    name: "git.branch_delete",
    description: "Delete one local branch whose tip equals expected, in one compare-and-delete. Refuses branch_absent when the branch does not exist, expected_head_mismatch when its tip differs, branch_checked_out when any worktree has it checked out, and pull_request_open when an open pull request on the mapped platform has it as its head; a failed platform read refuses with the platform's reason. The configured git-write branch allowlist applies, a local mapping refuses remote_scheme, and the remote branch is never deleted. Two GET requests per call; a pull request with another head than this branch refuses remote_response. The name goes at once: commits no other ref reaches stay only until git's garbage collection prunes them, and git.branch with the returned from makes the name again before that, so push work meant to be kept first. Returns ref, from and receipt_id.",
    visibility: Visibility::Verb,
    category: VerbCategory::Commissive,
    params: &[
        REPO,
        param("name", true, "Existing local branch to delete; the configured git-write branch allowlist applies."),
        param("expected", true, "Required exact 40-hex lowercase current tip of the branch. Omission, null and the zero object id refuse."),
        SESSION,
    ],
};
pub(crate) const MERGE: HandlerDef = HandlerDef {
    name: "git.merge",
    description: "Merge a published base into a branch in the repository, with no working tree, index or hook: merge-tree computes the merge, a clean one is committed with expected_head as the first parent and base as the second, author and committer from the actor's row as a tree commit takes them, and the branch moves by an exact expected-head compare. A clean merge is always a two-parent commit, never a fast-forward. A conflicted merge writes no commit and moves no ref: it refuses merge_conflict, and the refusal's detail is a JSON object with count and conflicts, every conflicted path with its type, never a prefix. Attributes are read from expected_head's tree and the repository's info/attributes; the built-in text, binary and union drivers apply, a driver the repository's config defines never runs and leaves its paths conflicted, and rename detection follows the repository's own merge config. base must be an existing commit, the current tip of a remote-tracking ref (merge_parent_unpublished otherwise) and not already in expected_head's history (merge_parent_already_merged). A git without merge-tree --write-tree or --attr-source refuses unsupported_toolchain naming the capability. Returns sha, parent, merge_parent, git_tree (git's tree object id), ref and receipt_id.",
    visibility: Visibility::Verb,
    category: VerbCategory::Commissive,
    params: &[
        REPO,
        param("branch", true, "Branch to merge into; the configured git-write branch allowlist applies."),
        param("expected_head", true, "Required 40-hex current head of branch. A mismatch refuses expected_head_mismatch before any merge is computed."),
        param("base", true, "Required 40-hex commit to merge in: the current tip of a remote-tracking ref, not already in expected_head's history."),
        param("message", true, "Commit message of the merge commit, under git.commit's message rules."),
        SESSION,
    ],
};
const REPO: ParamDef = param(
    "repo",
    true,
    "Absolute local repository path in the configured git allowlist.",
);

pub(crate) const CHECKOUT: HandlerDef = HandlerDef {
    name: "git.checkout",
    description: "Read one resolved commit into an immutable khive tree manifest without changing refs, index or working files. A symlink becomes a mode 120000 entry whose blob is its literal target; submodules refuse. With paths, only the entries at or beneath those paths are read, each path matched as literal text, into a scoped tree that git.commit refuses; a path that names nothing at the commit refuses path_not_found before any blob is read. Returns commit, tree (khive manifest), git_tree (the complete root Git tree of commit, including a scoped checkout), paths when given, and receipt_id.",
    visibility: Visibility::Verb,
    category: VerbCategory::Assertive,
    params: &[
        REPO,
        param("ref", true, "Commit SHA or ref resolved exactly once before reading its objects."),
        ParamDef {
            name: "paths",
            param_type: "array of string",
            required: false,
            description: "Optional 1 to 64 repository-relative paths, each a file or a directory, spelled as the tree names them. A leading or trailing slash, an empty, . or .. component, or a NUL refuses invalid_path, and a path inside another refuses overlapping_paths, both before git runs. A whole-tree checkout over the manifest limit refuses output_limit and says a checkout may name paths.",
            resolution_mode: IdResolutionMode::NotApplicable,
        },
        SESSION,
    ],
};
pub(crate) const DIFF: HandlerDef = HandlerDef {
    name: "git.diff",
    description: "Compare commits or khive tree manifests through diff-tree with external diff, text conversion, color and rename detection disabled. Tree entries support regular files (644/755) and symlinks (120000), whose blobs contain literal target bytes. Returns the diff blob, input pair, summary and receipt_id. With inline=true, also returns a cleaned UTF-8 prefix of at most 16,384 bytes in text, text_bytes, the complete cleaned text_total_bytes, text_truncated, text_altered and trust=untrusted; the raw blob is unchanged.",
    visibility: Visibility::Verb,
    category: VerbCategory::Assertive,
    params: &[REPO, param("input_kind", true, "Either commits or trees."), param("base", true, "Base commit/ref or tree manifest, according to input_kind."), param("head", true, "Head commit/ref or tree manifest, according to input_kind."), ParamDef { name: "inline", param_type: "boolean", required: false, description: "Default false. Include the leading 16 KiB of cleaned diff text with complete byte counts and alteration/truncation flags; omitted or false preserves the existing reply.", resolution_mode: IdResolutionMode::NotApplicable }, SESSION],
};
pub(crate) const RECEIPTS: HandlerDef = HandlerDef {
    name: "git.receipts",
    description: "List caller-owned durable git receipts in insertion order with stable offset pagination. An actor filter naming another caller refuses. Returns receipts and next_offset.",
    visibility: Visibility::Verb,
    category: VerbCategory::Assertive,
    params: &[
        param("repo", false, "Optional canonical repository filter."),
        param("actor", false, "Optional actor filter; must equal the authenticated caller."),
        SESSION,
        ParamDef { name: "limit", param_type: "integer", required: false, description: "Page size, 1 through 500; default 100.", resolution_mode: IdResolutionMode::NotApplicable },
        ParamDef { name: "offset", param_type: "integer", required: false, description: "Nonnegative insertion-order offset; default zero. Continue with next_offset until null.", resolution_mode: IdResolutionMode::NotApplicable },
    ],
};
pub(crate) const GATES: HandlerDef = HandlerDef {
    name: "git.gates",
    description: "Read effective repository allowlist rows, preserving their configured entry indices, branch patterns and access (read or write). target names the configured remote, slug, visibility and kind (local or platform); absent mappings return null and invalid mappings return kind=unavailable with a reason.",
    visibility: Visibility::Verb,
    category: VerbCategory::Assertive,
    params: &[REPO],
};
pub(crate) const RECONCILE: HandlerDef = HandlerDef {
    name: "git.reconcile",
    description: "Reconcile a caller-owned receipt without repeating its write. Local ref receipts require the receipt marker and SHA in the reflog, with that SHA at the current head or an ancestor. Push receipts require an acknowledged local marker and exact remote SHA; explicitly local remote mappings read that SHA without resolving credentials. PR merge receipts read platform merged state and SHA. Unknown PR open and review receipts remain unknown because they have no receipt-specific platform marker; no credential or platform read is attempted for them. Branch delete receipts report observed (ref_absent, ref_at_expected or ref_moved) and stay unknown, since a deleted ref keeps no marker. Missing evidence leaves unknown.",
    visibility: Visibility::Verb,
    category: VerbCategory::Assertive,
    params: &[param("receipt", true, "Caller-owned receipt UUID of a branch, tree commit, push, PR open, review or merge operation.")],
};

pub(crate) const STATUS: HandlerDef = HandlerDef {
    name: "git.status",
    description: "Read the working tree and index state as porcelain v2 without refreshing the index, taking a lock, or changing any file. Renames are not detected. Returns branch headers, a bounded entries page, and total, where total counts every entry git reported so total zero is a whole-repository claim. Takes no credential and writes no receipt.",
    visibility: Visibility::Verb,
    category: VerbCategory::Assertive,
    params: &[
        REPO,
        param("untracked", false, "Untracked file reporting: no, normal (default) or all."),
        ParamDef { name: "limit", param_type: "integer", required: false, description: "Entries returned, 1 through 5000; default 1000. total is never capped.", resolution_mode: IdResolutionMode::NotApplicable },
    ],
};
pub(crate) const LOG: HandlerDef = HandlerDef {
    name: "git.log",
    description: "Read a bounded page of commit history from one resolved ref, newest first, with decoration and color disabled and pathspecs taken literally. Returns sha, author name and email, authored_at, committed_at, subject and ordered parent ids per commit. body=true also returns the complete message after its subject and separating blank lines, preserving newlines and valid NUL characters; body defaults to false and leaves raw message encoding unchecked, preserving native Git subject normalization and encoding conversion. body=true requires a UTF-8 raw message even when Git can reencode it. Invalid UTF-8 metadata or malformed records also refuse git_failed; output beyond 64 MiB refuses output_limit. With body=true the reply also carries trust=untrusted; the marker is absent otherwise and body text is never cleaned. Takes no credential and writes no operation receipt.",
    visibility: Visibility::Verb,
    category: VerbCategory::Assertive,
    params: &[
        REPO,
        param("ref", false, "Commit SHA or ref resolved exactly once; default HEAD."),
        ParamDef { name: "limit", param_type: "integer", required: false, description: "Commits returned, 1 through 500; default 100.", resolution_mode: IdResolutionMode::NotApplicable },
        param("path", false, "Optional literal path filter; never interpreted as a glob or magic pathspec."),
        ParamDef { name: "body", param_type: "boolean", required: false, description: "Include each complete commit body; default false. Null and non-booleans refuse.", resolution_mode: IdResolutionMode::NotApplicable },
    ],
};

pub(crate) const IS_ANCESTOR: HandlerDef = HandlerDef {
    name: "git.is_ancestor",
    description: "Read whether base is an ancestor of head, resolving each selector once to a commit after the repository read allowlist and this verb's tool.check policy allow it. Returns repo, gate, resolved base and head ids, and is_ancestor. Equal commits give true; unrelated commits give false. Missing or non-commit objects and process failures refuse, never false. Takes no credential, writes no operation receipt and changes no object, ref, index or worktree.",
    visibility: Visibility::Verb,
    category: VerbCategory::Assertive,
    params: &[
        REPO,
        param("base", true, "Non-empty commit selector, resolved once with the checkout commit resolver."),
        param("head", true, "Non-empty commit selector, resolved once with the checkout commit resolver."),
    ],
};

pub(crate) const INIT: HandlerDef = HandlerDef {
    name: "git.init",
    description: "Initialize an allowlisted directory that exists and holds no repository yet, with no template so it inherits no sample hooks. A target that already holds a repository is refused rather than reinitialized. The operator creates and allowlists the path; this verb never creates one. Returns repo, the resolved initial branch, and receipt_id.",
    visibility: Visibility::Verb,
    category: VerbCategory::Commissive,
    params: &[
        REPO,
        param("branch", false, "Initial branch name; default main."),
        SESSION,
    ],
};
