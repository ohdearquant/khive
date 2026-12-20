UPDATE git_receipts SET inputs = ?1, result = ?2
WHERE id = ?3 AND namespace = ?4 AND actor = ?5 AND repo = ?6
AND verb = ?7 AND session_id IS ?8 AND started_at = ?9 AND inputs = ?10
AND disposition = 'unknown' AND finished_at IS NULL
AND verb IN ('git.pr_open', 'git.pr_edit', 'git.issue_open', 'git.issue_comment')
AND json_extract(inputs, '$.title') IS NULL AND json_extract(inputs, '$.body') IS NULL
