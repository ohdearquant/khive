use std::path::Path;

use anyhow::Result;
use khive_db::{AdminInspectionAccess, AdminInspectionError, AdminRecoveryReason, PageAccounting};
use serde_json::{json, Value};

use super::{db_command_targets, resolve_db_command_context, DbCheckArgs};

struct BackendReport {
    backend: String,
    current_version: Option<u32>,
    is_current: bool,
    ahead: bool,
    validation_error: Option<String>,
    pages: Option<PageAccounting>,
    integrity: Option<Vec<String>>,
    access: Option<AdminInspectionAccess>,
    inspection_error: Option<AdminInspectionError>,
    page_error: Option<String>,
    integrity_error: Option<String>,
}

impl BackendReport {
    fn read(backend: String, path: Option<&Path>, latest: u32, integrity: bool) -> Self {
        let mut report = Self {
            backend,
            current_version: Some(0),
            is_current: latest == 0,
            ahead: false,
            validation_error: None,
            pages: None,
            integrity: None,
            access: None,
            inspection_error: None,
            page_error: None,
            integrity_error: None,
        };
        let Some(path) = path else { return report };
        let inspected = match path.try_exists() {
            Ok(false) => return report,
            Ok(true) => khive_db::inspect_database(path, integrity),
            Err(error) => Err(AdminInspectionError::Unavailable(
                khive_db::error::SqliteError::Io(error),
            )),
        };
        match inspected {
            Ok(inspection) => {
                report.current_version = Some(inspection.schema_version);
                report.validation_error = inspection
                    .schema_validation_error
                    .map(|error| error.to_string());
                report.is_current =
                    inspection.schema_version == latest && report.validation_error.is_none();
                report.ahead = inspection.schema_version > latest;
                report.access = Some(inspection.access);
                match inspection.pages {
                    Ok(pages) => report.pages = Some(pages),
                    Err(error) => report.page_error = Some(error.to_string()),
                }
                match inspection.integrity {
                    Some(Ok(rows)) => report.integrity = Some(rows),
                    Some(Err(error)) => report.integrity_error = Some(error.to_string()),
                    None => {}
                }
            }
            Err(error) => {
                report.current_version = None;
                report.is_current = false;
                report.inspection_error = Some(error);
            }
        }
        report
    }

    fn incomplete(&self) -> bool {
        self.inspection_error.is_some()
            || self.page_error.is_some()
            || self.integrity_error.is_some()
    }

    fn error_summary(&self) -> String {
        let mut errors = Vec::new();
        if let Some(error) = &self.inspection_error {
            errors.push(error.to_string());
        }
        if let Some(error) = &self.page_error {
            errors.push(format!("page accounting: {error}"));
        }
        if let Some(error) = &self.integrity_error {
            errors.push(format!("integrity: {error}"));
        }
        format!("{}: {}", self.backend, errors.join(", "))
    }

    fn integrity_failed(&self) -> bool {
        self.integrity
            .as_ref()
            .is_some_and(|rows| rows.len() != 1 || rows[0] != "ok")
    }

    fn json(&self, latest: u32) -> Value {
        let mut row = json!({
            "backend": self.backend,
            "current_version": self.current_version,
            "latest_version": latest,
            "current": self.is_current,
            "ahead": self.ahead,
            "pending": self.current_version.map(|version| latest.saturating_sub(version)),
            "validation_error": self.validation_error,
            "page_size": self.pages.map(|pages| pages.page_size),
            "page_count": self.pages.map(|pages| pages.page_count),
            "freelist_count": self.pages.map(|pages| pages.freelist_count),
            "integrity": self.integrity,
        });
        if self.access == Some(AdminInspectionAccess::WalReader) {
            row["inspection_mode"] = json!("wal_reader");
        }
        if let Some(error) = &self.inspection_error {
            row["inspection_error"] = json!(error.to_string());
            match error {
                AdminInspectionError::RecoveryRequired { reason, .. } => {
                    row["status"] = json!("recovery_required");
                    row["recovery_reason"] = json!(match reason {
                        AdminRecoveryReason::MissingSharedMemory => "missing_shared_memory",
                        AdminRecoveryReason::UnusableSharedMemory => "unusable_shared_memory",
                    });
                }
                AdminInspectionError::Unavailable(_) => row["status"] = json!("unavailable"),
            }
        }
        if let Some(error) = &self.page_error {
            row["page_error"] = json!(error);
        }
        if let Some(error) = &self.integrity_error {
            row["integrity_error"] = json!(error);
        }
        row
    }

    fn print_human(&self) {
        let Some(version) = self.current_version else {
            let state = if matches!(
                self.inspection_error,
                Some(AdminInspectionError::RecoveryRequired { .. })
            ) {
                "needs recovery"
            } else {
                "unavailable"
            };
            println!(
                "{}: {state} — {}",
                self.backend,
                self.inspection_error
                    .as_ref()
                    .expect("unreadable backend has an error")
            );
            return;
        };
        let state = if let Some(error) = &self.validation_error {
            format!("invalid current-schema state — {error}")
        } else if self.ahead {
            "ahead — incompatible with this build".to_owned()
        } else if self.is_current {
            "current".to_owned()
        } else {
            "behind — run: kkernel db migrate".to_owned()
        };
        let mut line = format!("{}: V{version} ({state})", self.backend);
        if self.access == Some(AdminInspectionAccess::WalReader) {
            line.push_str(", WAL reader (shared-memory slots may change)");
        }
        if let Some(pages) = self.pages {
            let free_percent = if pages.page_count == 0 {
                0.0
            } else {
                pages.freelist_count as f64 * 100.0 / pages.page_count as f64
            };
            line.push_str(&format!(
                ", {} pages of {} bytes, {} free ({free_percent:.1}%)",
                pages.page_count, pages.page_size, pages.freelist_count
            ));
        }
        if let Some(error) = &self.page_error {
            line.push_str(&format!(", page accounting unavailable: {error}"));
        }
        if let Some(rows) = &self.integrity {
            if self.integrity_failed() {
                line.push_str(&format!(", integrity: {} problem(s)", rows.len()));
            } else {
                line.push_str(", integrity: ok");
            }
        }
        if let Some(error) = &self.integrity_error {
            line.push_str(&format!(", integrity unavailable: {error}"));
        }
        println!("{line}");
        if self.integrity_failed() {
            for row in self.integrity.iter().flatten() {
                println!("  {row}");
            }
        }
    }
}

pub(super) async fn run(args: DbCheckArgs) -> Result<()> {
    let context = resolve_db_command_context(args.db.as_deref(), args.config.as_deref())?;
    let latest = khive_db::migrations::latest_schema_version();
    let targets = db_command_targets(context, args.backend.as_deref())?;
    let reports: Vec<_> = targets
        .into_iter()
        .map(|(backend, path)| {
            BackendReport::read(backend, path.as_deref(), latest, args.integrity)
        })
        .collect();
    let incomplete = reports.iter().any(BackendReport::incomplete);
    if args.human {
        for report in &reports {
            report.print_human();
        }
    } else {
        let mut reply = json!({
            "current": reports.iter().all(|report| report.is_current),
            "latest_version": latest,
            "backends": reports.iter().map(|report| report.json(latest)).collect::<Vec<_>>(),
        });
        if incomplete {
            reply["complete"] = json!(false);
        }
        println!("{}", serde_json::to_string(&reply).expect("serialize"));
    }
    if incomplete {
        let summary = reports
            .iter()
            .filter(|report| report.incomplete())
            .map(BackendReport::error_summary)
            .collect::<Vec<_>>()
            .join("; ");
        anyhow::bail!("database inspection incomplete ({summary})");
    }
    if args.strict && reports.iter().any(|report| !report.is_current) {
        let summary = reports
            .iter()
            .filter(|report| !report.is_current)
            .map(|report| {
                let version = report
                    .current_version
                    .expect("complete reports have a version");
                report
                    .validation_error
                    .as_ref()
                    .map(|error| format!("{}: V{version}, {error}", report.backend))
                    .unwrap_or_else(|| format!("{}: V{version}", report.backend))
            })
            .collect::<Vec<_>>()
            .join("; ");
        anyhow::bail!("schema topology is not current ({summary}); V{latest} with a complete canonical attachment cutover is required");
    }
    if args.strict && reports.iter().any(BackendReport::integrity_failed) {
        let summary = reports
            .iter()
            .filter(|report| report.integrity_failed())
            .map(|report| {
                format!(
                    "{}: {} problem(s)",
                    report.backend,
                    report.integrity.as_ref().map_or(0, Vec::len)
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        anyhow::bail!("integrity check failed ({summary})");
    }
    Ok(())
}
