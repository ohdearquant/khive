SELECT id FROM git_receipts WHERE namespace=?1 AND repo=?2 AND actor=?3 AND verb='git.issue_open' AND disposition='committed' AND json_extract(result,'$.number')=?4 LIMIT 1
