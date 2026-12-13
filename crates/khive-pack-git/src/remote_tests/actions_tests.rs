//! Frozen endpoint fixtures for ADR-182 A38. No network, wall clock or hosted runner.
use super::*;

const RUNS: &str = "git.runs";
const JOBS: &str = "git.run_jobs";
const LOG: &str = "git.job_log";

fn actions(f: &Fixture, path: &str, response: Value) {
    f.remote
        .state
        .lock()
        .unwrap()
        .actions
        .insert(format!("repos/{SLUG}/actions/{path}"), vec![response]);
}

async fn read(f: &Fixture, verb: &str, params: Value) -> Value {
    let reply = f.call(&f.actor, verb, params).await.unwrap();
    assert_eq!(
        reply["repo"],
        f.repo.canonicalize().unwrap().display().to_string()
    );
    assert_eq!(
        reply["gate"],
        json!({"decision":"allow","source":"git_write.allowed","id":0})
    );
    assert_eq!(reply["slug"], SLUG);
    assert_eq!(reply["trust"], "untrusted");
    assert!(reply["text_altered"].is_boolean());
    reply
}

async fn refusal(f: &Fixture, verb: &str, params: Value, why: &str) {
    let err = f
        .call(&f.actor, verb, params)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains(why), "{verb}: {err}");
}

fn workflow(id: u64) -> Value {
    json!({"id":id,"workflow_id":31,"name":"checks","event":"push",
        "head_sha":"A".repeat(40),"head_branch":"main","status":"completed","conclusion":"success",
        "created_at":"2026-12-01T01:20:30Z","updated_at":"2026-12-01T01:22:00Z","run_attempt":3})
}

fn job(id: u64) -> Value {
    json!({"id":id, "run_id":80, "run_attempt":3, "head_sha":"a".repeat(40),
    "run_url": format!("https://api.github.com/repos/{SLUG}/actions/runs/80"),
    "check_run_url": format!("https://api.github.com/repos/{SLUG}/check-runs/{}",id+900),
    "name":"tests","status":"completed","conclusion":"failure",
    "created_at":"2026-12-01T01:20:30.875Z", "started_at":"2026-12-01T03:20:32+02:00",
    "completed_at":"2026-12-01T01:20:32.125Z",
    "steps":[
        {"number":3,"name":"First","status":"completed","conclusion":"failure",
        "started_at":"2026-12-01T01:20:32Z","completed_at":"2026-12-01T01:20:32.050Z"},
        {"number":1,"name":"Last","status":"skipped","conclusion":null,
        "started_at":null,"completed_at":null}
    ]})
}

fn page(f: &Fixture, n: usize, total: usize, jobs: Vec<Value>) {
    actions(
        f,
        &format!("runs/80/attempts/3/jobs?per_page=100&page={n}"),
        json!({"total_count":total,"jobs":jobs}),
    );
}

fn ready(f: &Fixture, log: &[u8]) {
    actions(f, "runs/80", workflow(80));
    let mut check = log_run(907, "github-actions", "completed");
    check["details_url"] = json!(format!("https://github.com/{SLUG}/actions/runs/80/job/7"));
    let mut state = f.remote.state.lock().unwrap();
    state.check_runs = vec![check];
    state.jobs.insert(7, job(7));
    state.logs.insert(7, log.to_vec());
}

#[tokio::test]
async fn runs_filters_order_limits_and_platform_fields() {
    let f = Fixture::new(true, None).await;
    f.policy(&f.actor, RUNS, "allow").await;
    let mut running = workflow(80);
    running["conclusion"] = Value::Null;
    running["head_branch"] = Value::Null;
    running["status"] = json!("in_progress");
    running["name"] = json!("L\u{202e}inux");
    let payload = json!({"workflow_runs":[running,workflow(81)],"total_count":9});
    actions(&f, "runs?per_page=20&page=1", payload);
    let first = read(&f, RUNS, json!({})).await;
    assert_eq!(first["total"], 9);
    assert_eq!(first["truncated"], true);
    assert_eq!(first["text_altered"], true);
    assert_eq!(
        first["filters"],
        json!({"workflow":null,"branch":null,"event":null,"status":null,"limit":20})
    );
    running["name"] = json!("Linux");
    running["head_sha"] = json!("a".repeat(40));
    let mut finished = workflow(81);
    finished["head_sha"] = json!("a".repeat(40));
    assert_eq!(first["runs"], json!([running, finished]));
    let path =
        "workflows/31/runs?per_page=1&page=1&branch=a%2Fb%20%26%3F&event=x%3Dy%23&status=completed";
    actions(
        &f,
        path,
        json!({"workflow_runs":[workflow(81)],"total_count":1}),
    );
    let filters =
        json!({"workflow":31,"branch":"a/b &?","event":"x=y#","status":"completed","limit":1});
    let mut params = filters.clone();
    params["workflow"] = json!(31.0);
    params["limit"] = json!(1.0);
    let reply = read(&f, RUNS, params).await;
    assert_eq!(reply["filters"], filters);
    assert_eq!(reply["truncated"], false);
    assert_eq!(reply["text_altered"], false);
    assert_eq!(
        runs_paths(&runs_calls(&f)),
        [
            format!("repos/{SLUG}"),
            format!("repos/{SLUG}/actions/runs?per_page=20&page=1"),
            format!("repos/{SLUG}"),
            format!("repos/{SLUG}/actions/{path}"),
        ]
    );
    let schema = crate::input_schema::for_verb(RUNS).unwrap();
    let statuses = schema["properties"]["status"]["enum"].as_array().unwrap();
    assert_eq!(statuses.len(), 14);
    for status in statuses {
        let name = status.as_str().unwrap();
        let path = format!("runs?per_page=100&page=1&status={name}");
        actions(&f, &path, json!({"workflow_runs":[],"total_count":0}));
        let reply = read(&f, RUNS, json!({"limit":100,"status":status})).await;
        assert_eq!(reply["runs"], json!([]));
        assert_eq!(reply["filters"]["status"], *status);
    }
}

#[tokio::test]
async fn runs_refuse_malformed_lists_and_rows() {
    let f = Fixture::new(true, None).await;
    f.policy(&f.actor, RUNS, "allow").await;
    let path = "runs?per_page=1&page=1";
    for payload in [
        json!({"workflow_runs":{},"total_count":1}),
        json!({"workflow_runs":[workflow(81)],"total_count":0}),
        json!({"workflow_runs":[workflow(81),workflow(82)],"total_count":2}),
        json!({"workflow_runs":[],"total_count":null}),
    ] {
        actions(&f, path, payload);
        refusal(&f, RUNS, json!({"limit":1}), "remote_response").await;
    }
    for (key, bad) in [
        ("id", json!(0)),
        ("workflow_id", json!(-1)),
        ("run_attempt", json!(0)),
        ("name", json!(null)),
        ("head_sha", json!("b".repeat(39))),
        ("event", json!({})),
        ("status", json!(true)),
        ("conclusion", json!(1)),
        ("head_branch", json!([])),
        ("updated_at", json!("invalid")),
        ("created_at", Value::Null),
    ] {
        let mut row = workflow(80);
        row[key] = bad;
        actions(&f, path, json!({"workflow_runs":[row],"total_count":1}));
        refusal(&f, RUNS, json!({"limit":1}), "remote_response").await;
    }
}

#[tokio::test]
async fn jobs_pin_the_observed_attempt_and_retain_step_order_and_fractions() {
    let f = Fixture::new(true, None).await;
    f.policy(&f.actor, JOBS, "allow").await;
    // A concurrent rerun advances the live endpoint immediately after our first read.
    let mut rerun = workflow(80);
    rerun["run_attempt"] = json!(4);
    f.remote.state.lock().unwrap().actions.insert(
        format!("repos/{SLUG}/actions/runs/80"),
        vec![rerun, workflow(80)],
    );
    let mut missing = job(7);
    missing.as_object_mut().unwrap().remove("created_at");
    missing.as_object_mut().unwrap().remove("run_attempt");
    missing["name"] = json!("T\u{200b}ests");
    missing["steps"][0]["name"] = json!("\u{2029}First");
    let mut queued = job(8);
    queued["started_at"] = Value::Null;
    queued["completed_at"] = Value::Null;
    queued["status"] = json!("queued");
    queued["conclusion"] = Value::Null;
    queued["steps"] = json!([]);
    let mut jobs: Vec<_> = (9..107).map(job).collect();
    jobs.extend([missing, queued]);
    page(&f, 1, 104, jobs);
    let mut skipped = job(120);
    skipped["created_at"] = Value::Null;
    page(&f, 2, 104, vec![skipped]);
    let reply = read(&f, JOBS, json!({"run_id":80.0})).await;
    assert_eq!(reply["run_id"], 80);
    assert_eq!(reply["run_attempt"], 3);
    assert_eq!(reply["total"], 104);
    assert_eq!(reply["truncated"], true);
    assert_eq!(reply["text_altered"], true);
    let rows = reply["jobs"].as_array().unwrap();
    assert_eq!(rows.len(), 101);
    assert_eq!(rows[0]["id"], 9);
    assert_eq!(rows[0]["queue_seconds"], 1.125);
    assert_eq!(rows[0]["run_seconds"], 0.125);
    assert_eq!(rows[0]["steps"], job(9)["steps"]);
    assert_eq!(rows[98]["name"], "Tests");
    assert_eq!(rows[98]["steps"], job(7)["steps"]);
    for index in [98, 100] {
        assert_eq!(rows[index].get("created_at"), Some(&Value::Null));
        assert_eq!(rows[index].get("queue_seconds"), Some(&Value::Null));
        assert_eq!(rows[index]["run_seconds"], 0.125);
    }
    assert_eq!(rows[99]["steps"], json!([]));
    assert_eq!(rows[99].get("queue_seconds"), Some(&Value::Null));
    assert_eq!(rows[99].get("run_seconds"), Some(&Value::Null));
    assert_eq!(
        runs_paths(&runs_calls(&f)),
        [
            format!("repos/{SLUG}"),
            format!("repos/{SLUG}/actions/runs/80"),
            format!("repos/{SLUG}/actions/runs/80/attempts/3/jobs?per_page=100&page=1"),
            format!("repos/{SLUG}/actions/runs/80/attempts/3/jobs?per_page=100&page=2"),
        ]
    );
}

#[tokio::test]
async fn jobs_stop_at_total_or_ten_pages_and_reject_drift() {
    let f = Fixture::new(true, None).await;
    f.policy(&f.actor, JOBS, "allow").await;
    actions(&f, "runs/80", workflow(80));
    let jobs = |from| (from..from + 100).map(job).collect::<Vec<_>>();
    let params = json!({"run_id":80});
    page(&f, 1, 100, jobs(1));
    let reply = read(&f, JOBS, params.clone()).await;
    assert_eq!(reply["truncated"], false);
    assert_eq!(runs_calls(&f).len(), 3);
    page(&f, 1, 101, jobs(1));
    page(&f, 2, 102, vec![job(101)]);
    refusal(&f, JOBS, params.clone(), "remote_response").await;
    page(&f, 2, 101, vec![job(100)]);
    refusal(&f, JOBS, params.clone(), "remote_response").await;
    page(&f, 2, 101, vec![job(101), job(102)]);
    refusal(&f, JOBS, params.clone(), "remote_response").await;
    let mut oversized = jobs(1);
    oversized.push(job(101));
    page(&f, 1, 101, oversized);
    refusal(&f, JOBS, params.clone(), "remote_response").await;
    for n in 1..=10 {
        page(&f, n, 1001, jobs((n as u64 - 1) * 100 + 1));
    }
    let before = runs_calls(&f).len();
    let reply = read(&f, JOBS, params).await;
    assert_eq!(reply["total"], 1001);
    assert_eq!(reply["truncated"], true);
    assert_eq!(reply["jobs"].as_array().unwrap().len(), 1000);
    assert_eq!(reply["jobs"][999]["id"], 1000);
    assert_eq!(runs_calls(&f).len() - before, 12);
}

#[tokio::test]
async fn jobs_require_valid_identity_unique_numbers_and_ordered_clocks() {
    let f = Fixture::new(true, None).await;
    f.policy(&f.actor, JOBS, "allow").await;
    let params = json!({"run_id":80});
    for run in [
        workflow(79),
        json!({"id":80}),
        json!({"id":80,"run_attempt":0}),
    ] {
        actions(&f, "runs/80", run);
        refusal(&f, JOBS, params.clone(), "remote_response").await;
    }
    actions(&f, "runs/80", workflow(80));
    for (pointer, bad) in [
        ("/id", json!(0)),
        ("/run_id", json!(81)),
        ("/run_attempt", json!(4)),
        ("/run_attempt", json!(null)),
        (
            "/run_url",
            json!("https://api.github.com/repos/other/project/actions/runs/80"),
        ),
        (
            "/check_run_url",
            json!(format!(
                "https://api.github.com/repos/{SLUG}/check-runs/0907"
            )),
        ),
        ("/created_at", json!(7)),
        ("/created_at", json!("2026-12-01T01:20:32.001Z")),
        ("/started_at", json!("missing")),
        ("/completed_at", json!("2026-12-01T01:20:31.999Z")),
        ("/name", json!(null)),
        ("/steps", json!({})),
        ("/steps/0/number", json!(0)),
        ("/steps/0/number", json!(1)),
        ("/steps/0/completed_at", json!("2026-12-01T01:20:31Z")),
        ("/steps/1/started_at", json!(false)),
        ("/steps/1/conclusion", json!([])),
    ] {
        let mut row = job(7);
        *row.pointer_mut(pointer).unwrap() = bad;
        page(&f, 1, 1, vec![row]);
        refusal(&f, JOBS, params.clone(), "remote_response").await;
    }
    let mut row = job(7);
    row["started_at"] = Value::Null;
    row["completed_at"] = json!("2026-12-01T01:20:29Z");
    page(&f, 1, 1, vec![row]);
    refusal(&f, JOBS, params, "remote_response").await;
}

#[tokio::test]
async fn job_log_count_tail_and_blob_use_the_same_cleaned_text_and_distinct_ids() {
    let f = Fixture::new(true, None).await;
    let store = log_store(&f);
    f.policy(&f.actor, LOG, "allow").await;
    let lines = (0..60)
        .map(|n| format!("a.*{n}\nother\n"))
        .collect::<String>();
    let log = format!("{lines}\x1b[31ma.*60\x1b[0m {SECRET}\r\n");
    ready(&f, log.as_bytes());
    let clean = format!("{lines}a.*60 [redacted]\n");
    let receipt = state_receipt_count(&f, &f.actor).await;
    let refs = git(&f.repo, &["show-ref"]);
    let reply = read(
        &f,
        LOG,
        json!({"job_id":7.0,"grep":"a.*","tail_lines":50.0}),
    )
    .await;
    assert_eq!(reply["job_id"], 7);
    assert_eq!(reply["check_run_id"], 907);
    assert_eq!(reply["run_id"], 80);
    assert_eq!(reply["grep"], "a.*");
    assert_eq!(reply["matched_lines"], 61);
    assert_eq!(reply["match_scope"], "kept_log");
    let tail = (11..60).map(|n| format!("a.*{n}\n")).collect::<String>() + "a.*60 [redacted]\n";
    assert_eq!(reply["tail"], tail);
    assert_eq!(reply["complete"], true);
    assert_eq!(reply["bytes"], clean.len());
    assert_eq!(reply["total_bytes"], log.len());
    assert_eq!(reply["kept_bytes"], log.len());
    assert_eq!(reply["text_altered"], true);
    assert_eq!(log_stored(&store, &reply).await, clean);
    assert!(!reply.to_string().contains(SECRET));
    let calls = runs_calls(&f);
    assert_eq!(
        runs_paths(&calls),
        [
            format!("repos/{SLUG}"),
            format!("repos/{SLUG}/actions/jobs/7"),
            format!("repos/{SLUG}/actions/runs/80"),
            format!("repos/{SLUG}/check-runs/907"),
            format!("repos/{SLUG}/actions/jobs/7/logs"),
        ]
    );
    assert_eq!(calls[4]["op"], "download");
    assert_eq!(calls[4]["limit"], 8 * 1024 * 1024);
    assert!(calls[..4]
        .iter()
        .all(|c| c["method"] == "GET" && c["body"].is_null()));
    let all = read(&f, LOG, json!({"job_id":7})).await;
    let none = read(&f, LOG, json!({"job_id":7,"grep":"no match"})).await;
    let zero = read(
        &f,
        LOG,
        json!({"job_id":7,"grep":"[redacted]","tail_lines":0}),
    )
    .await;
    assert_eq!(all["matched_lines"], 121);
    assert_eq!(all.get("grep"), Some(&Value::Null));
    assert_eq!(all["tail"], clean);
    assert_eq!(none["matched_lines"], 0);
    assert_eq!(none["tail"], "");
    assert_eq!(zero["matched_lines"], 1);
    assert!(zero.get("tail").is_none());
    for other in [all, none, zero] {
        assert_eq!(other["log"], reply["log"]);
    }
    assert_eq!(state_receipt_count(&f, &f.actor).await, receipt);
    assert_eq!(git(&f.repo, &["show-ref"]), refs);
    assert_eq!(f.remote.writes(), 0);
}

#[tokio::test]
async fn job_log_bounds_storage_matches_and_utf8_tail_independently() {
    let f = Fixture::new(true, None).await;
    f.policy(&f.actor, LOG, "allow").await;
    let store = log_store(&f);
    let log = format!("{}\n", "é".repeat(8193));
    ready(&f, log.as_bytes());
    let full = read(&f, LOG, json!({"job_id":7,"tail_lines":200})).await;
    assert_eq!(log_stored(&store, &full).await, log);
    assert_eq!(full["tail"], &log[4..]);
    let max = read(&f, LOG, json!({"job_id":7,"grep":"é".repeat(128)})).await;
    assert_eq!(max["matched_lines"], 1);
    assert_eq!(max["log"], full["log"]);
    let many = (1..=205).map(|i| format!("item {i}\n")).collect::<String>();
    ready(&f, many.as_bytes());
    let default = read(&f, LOG, json!({"job_id":7})).await;
    assert_eq!(default["matched_lines"], 205);
    assert_eq!(
        default["tail"],
        many.lines()
            .skip(5)
            .map(|s| format!("{s}\n"))
            .collect::<String>()
    );
    let log = "hit\né\nhit\nhit";
    ready(&f, log.as_bytes());
    let _limit = LogLimit::set(9);
    let narrow = read(&f, LOG, json!({"job_id":7,"grep":"hit","tail_lines":1})).await;
    assert_eq!(narrow["complete"], false);
    assert_eq!(narrow["kept_bytes"], 9);
    assert_eq!(narrow["total_bytes"], log.len());
    assert_eq!(narrow["matched_lines"], 2);
    assert_eq!(narrow["match_scope"], "kept_log");
    assert_eq!(narrow["tail"], "hit");
    assert_eq!(narrow["text_altered"], true);
    assert_eq!(log_stored(&store, &narrow).await, "�\nhit\nhit");
}

#[tokio::test]
async fn job_log_refuses_unfinished_or_unrelated_resources_before_download() {
    let f = Fixture::new(true, None).await;
    f.policy(&f.actor, LOG, "allow").await;
    log_store(&f);
    for (which, pointer, bad) in [
        ("job", "/id", json!(907)),
        ("job", "/status", json!("in_progress")),
        ("job", "/head_sha", json!("b".repeat(40))),
        (
            "job",
            "/check_run_url",
            json!(format!(
                "https://api.github.com/repos/{SLUG}/check-runs/907?x"
            )),
        ),
        (
            "job",
            "/check_run_url",
            json!("https://api.github.com/repos/elsewhere/project/check-runs/907"),
        ),
        (
            "job",
            "/run_url",
            json!(format!(
                "https://api.github.com/repos/{SLUG}/actions/runs/81"
            )),
        ),
        ("run", "/id", json!(79)),
        ("run", "/head_sha", json!("c".repeat(40))),
        ("check", "/app/slug", json!("other")),
        ("check", "/status", json!("queued")),
        ("check", "/head_sha", json!("d".repeat(40))),
        (
            "check",
            "/details_url",
            json!(format!("https://github.com/{SLUG}/actions/runs/80/job/907")),
        ),
        (
            "check",
            "/details_url",
            json!(format!("https://github.com/{SLUG}/actions/runs/81/job/7")),
        ),
    ] {
        ready(&f, b"never downloaded");
        {
            let mut s = f.remote.state.lock().unwrap();
            let source = match which {
                "job" => s.jobs.get_mut(&7).unwrap(),
                "run" => &mut s
                    .actions
                    .get_mut(&format!("repos/{SLUG}/actions/runs/80"))
                    .unwrap()[0],
                _ => &mut s.check_runs[0],
            };
            *source.pointer_mut(pointer).unwrap() = bad;
        }
        let why = if which == "job" && pointer == "/status" {
            "check_not_completed"
        } else {
            "remote_response"
        };
        refusal(&f, LOG, json!({"job_id":7}), why).await;
    }
    ready(&f, b"never downloaded");
    f.remote.state.lock().unwrap().check_runs[0]["run_id"] = json!(81);
    refusal(&f, LOG, json!({"job_id":7}), "remote_response").await;
    ready(&f, b"never downloaded");
    {
        let mut state = f.remote.state.lock().unwrap();
        let mut wrong_id = state.check_runs[0].clone();
        wrong_id["id"] = json!(7);
        state
            .actions
            .insert(format!("repos/{SLUG}/check-runs/907"), vec![wrong_id]);
    }
    refusal(&f, LOG, json!({"job_id":7}), "remote_response").await;
    assert!(!runs_calls(&f).iter().any(|call| call["op"] == "download"));
}

fn calls() -> [(&'static str, Value); 3] {
    [
        (RUNS, json!({})),
        (JOBS, json!({"run_id":80})),
        (LOG, json!({"job_id":7})),
    ]
}

#[tokio::test]
async fn actions_validate_all_keys_and_bounds_before_the_gate() {
    let f = Fixture::new(true, None).await;
    let count = || crate::local_handlers::policy_check_count(&f.actor);
    let before = count();
    for (verb, params) in calls() {
        f.policy(&f.actor, verb, "allow").await;
        let mut unknown = params;
        unknown["unrecognized"] = json!(true);
        refusal(&f, verb, unknown, "unknown field").await;
    }
    for (verb, key) in [
        (RUNS, "limit"),
        (RUNS, "workflow"),
        (JOBS, "run_id"),
        (LOG, "job_id"),
        (LOG, "tail_lines"),
    ] {
        for n in [
            json!(-1),
            json!(1.5),
            json!(null),
            json!("7"),
            json!(0),
            json!(true),
        ] {
            if key == "tail_lines" && n == 0 {
                continue;
            }
            let mut args = if key == "tail_lines" {
                json!({"job_id":7})
            } else {
                json!({})
            };
            args[key] = n;
            refusal(&f, verb, args, "invalid_params").await;
        }
    }
    for (verb, key) in [
        (RUNS, "branch"),
        (RUNS, "event"),
        (RUNS, "status"),
        (LOG, "grep"),
    ] {
        for raw in [
            json!(""),
            json!(null),
            json!("a\0b"),
            json!("é".repeat(129)),
            json!(33),
        ] {
            let mut args = if verb == LOG {
                json!({"job_id":7})
            } else {
                json!({})
            };
            args[key] = raw;
            refusal(&f, verb, args, "invalid_params").await;
        }
    }
    for (verb, args) in [
        (JOBS, json!({})),
        (LOG, json!({})),
        (LOG, json!({"job_id":7,"tail_lines":201})),
        (RUNS, json!({"status":"Completed"})),
        (RUNS, json!({"limit":101})),
    ] {
        refusal(&f, verb, args, "invalid_params").await;
    }
    assert_eq!(count(), before);
    assert!(runs_calls(&f).is_empty());
    assert!(log_reads(&f).is_none());
}

#[tokio::test]
async fn actions_require_each_grant_policy_and_verified_repository() {
    let no = Fixture::new(false, None).await;
    let checks = crate::local_handlers::policy_check_count(&no.actor);
    for (verb, args) in calls() {
        no.policy(&no.actor, verb, "allow").await;
        refusal(&no, verb, args, "not_configured").await;
    }
    assert_eq!(crate::local_handlers::policy_check_count(&no.actor), checks);
    assert!(runs_calls(&no).is_empty());
    assert!(log_reads(&no).is_none());
    drop(no);

    let f = Fixture::new(true, None).await;
    for (verb, args) in calls() {
        refusal(&f, verb, args.clone(), "policy_denied").await;
        f.policy(&f.actor, verb, "deny").await;
        refusal(&f, verb, args, "policy_denied").await;
        f.policy(&f.actor, verb, "allow").await;
    }
    assert!(f.call(&f.actor, LOG, json!({"job_id":7})).await.is_err());
    assert!(runs_calls(&f).is_empty());
    assert!(log_reads(&f).is_none());
    log_store(&f);
    for mismatch in ["visibility", "slug"] {
        f.remote.state.lock().unwrap().mismatch = Some(mismatch);
        for (verb, args) in calls() {
            refusal(&f, verb, args, "repository_identity_mismatch").await;
        }
    }
    assert_eq!(
        runs_paths(&runs_calls(&f)),
        vec![format!("repos/{SLUG}"); 6]
    );
}

#[tokio::test]
async fn actions_permission_is_only_evidence_for_an_actions_authorization_refusal() {
    let f = Fixture::new(true, None).await;
    log_store(&f);
    ready(&f, b"bounded");
    for verb in [RUNS, JOBS, LOG, "git.check_log"] {
        f.policy(&f.actor, verb, "allow").await;
    }
    let params = json!({"job_id":7});
    for (verb, args, path, status, permission) in [
        (
            RUNS,
            json!({}),
            "actions/runs?per_page=20&page=1",
            401,
            true,
        ),
        (JOBS, json!({"run_id":80}), "actions/runs/80", 403, true),
        (
            JOBS,
            json!({"run_id":80}),
            "actions/runs/80/attempts/3/jobs?per_page=100&page=1",
            404,
            true,
        ),
        (LOG, params.clone(), "actions/jobs/7", 403, true),
        (LOG, params.clone(), "actions/jobs/7/logs", 404, true),
        (LOG, params.clone(), "actions/jobs/7/logs", 410, false),
        (LOG, params.clone(), "actions/runs/80", 422, false),
        (LOG, params.clone(), "check-runs/907", 403, false),
        (LOG, params.clone(), "", 404, false),
        (
            "git.check_log",
            json!({"check_run":907}),
            "actions/jobs/907",
            403,
            false,
        ),
    ] {
        let method = if path.ends_with("/logs") {
            "DOWNLOAD"
        } else {
            "GET"
        };
        let path = format!("repos/{SLUG}/{path}")
            .trim_end_matches('/')
            .to_owned();
        set_reported_failure(
            &f,
            method,
            path,
            ApiFailure::Refused(ApiRefusal::from_response(
                status,
                br#"{"message":"declined"}"#,
                Some(SECRET),
            )),
        );
        let error = reported_refusal_message(f.call(&f.actor, verb, args).await.unwrap_err());
        let suffix = if permission {
            "; required_permission=\"actions:read\""
        } else {
            ""
        };
        assert!(
            error.ends_with(&format!(
                "remote_refused: status {status}: declined{suffix}"
            )),
            "{error}"
        );
    }
    set_reported_failure(
        &f,
        "GET",
        format!("repos/{SLUG}/actions/jobs/7"),
        ApiFailure::Remote(RemoteError::RateLimited {
            reset: Some(314159),
        }),
    );
    let error = f.call(&f.actor, LOG, params).await.unwrap_err().to_string();
    assert!(
        error.contains("remote_rate_limited") && error.contains("314159"),
        "{error}"
    );
    assert!(!error.contains("required_permission"));
    assert!(f.remote.state.lock().unwrap().reported_failures.is_empty());
    assert_eq!(f.remote.writes(), 0);
}
