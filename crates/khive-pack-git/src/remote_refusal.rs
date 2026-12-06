use crate::local_handlers::Failure;
use crate::remote_transport::{ApiFailure, ApiRefusal};

#[derive(Clone, Copy)]
pub(crate) enum RefusalStep {
    IdentityRead,
    RepositoryRead,
    HeadRefRead,
    Create,
    PullRequestRead,
    ReviewSubmit,
    ReviewDecisionRead,
    ReviewListRead,
    Merge,
}

impl RefusalStep {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::IdentityRead => "identity_read",
            Self::RepositoryRead => "repository_read",
            Self::HeadRefRead => "head_ref_read",
            Self::Create => "create",
            Self::PullRequestRead => "pull_request_read",
            Self::ReviewSubmit => "review_submit",
            Self::ReviewDecisionRead => "review_decision_read",
            Self::ReviewListRead => "review_list_read",
            Self::Merge => "merge",
        }
    }
}

pub(crate) struct ReportedRefusal {
    pub(crate) evidence: ApiRefusal,
    pub(crate) step: Option<RefusalStep>,
}

impl Failure {
    pub(crate) fn at_pr_step(self, verb: &str, step: RefusalStep) -> Self {
        if matches!(verb, "git.pr_open" | "git.pr_review" | "git.pr_merge") {
            self.at_step(step)
        } else {
            self
        }
    }

    pub(crate) fn at_step(mut self, step: RefusalStep) -> Self {
        if let (false, "remote_refused", Some(refusal)) =
            (self.ambiguous, self.reason, &mut self.remote_refusal)
        {
            refusal.step = Some(step);
            if let Some(detail) = &mut self.detail {
                *detail = format!("step={}; {detail}", step.as_str());
            }
        }
        self
    }
}

impl From<ApiFailure> for Failure {
    fn from(error: ApiFailure) -> Self {
        match error {
            ApiFailure::Remote(error) => error.into(),
            ApiFailure::Refused(refusal) => {
                let mut detail = format!("status {}", refusal.status());
                if let Some(message) = refusal.message() {
                    detail.push_str(": ");
                    detail.push_str(message);
                }
                if refusal.message_cut() {
                    detail.push_str(" [cut at 1000 characters]");
                }
                Self {
                    reason: "remote_refused",
                    ambiguous: false,
                    detail: Some(detail),
                    remote_refusal: Some(ReportedRefusal {
                        evidence: refusal,
                        step: None,
                    }),
                }
            }
        }
    }
}
