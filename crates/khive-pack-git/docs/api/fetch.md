# `git.fetch` transport diagnostics

`git.fetch` keeps its existing inputs, receipt and refusal reasons. When a transfer fails for
a transport reason, `remote_unavailable` includes `transport_class=<class>` beside the receipt
id. The receipt result records the same class under `transport.class`.

The closed classes are `dns`, `connect`, `tls`, `http`, `auth`, `timeout`, `spawn`, `io` and
`unclassified`. Native process outcomes identify timeout, spawn and I/O failures. A nonzero
exit is classified only from recognized bounded cause evidence; unfamiliar, non-UTF-8 or
conflicting evidence remains unclassified. Existing transports that implement only `fetch`
remain compatible: an unavailable result is unclassified.

An observed HTTP error status from 400 through 599 is a number at
`result.transport.http_status`, and appears as `http_status=<number>` in the error detail,
independently of class. A 401 is `auth` with 401. A 403 is `http` with 403 unless separate
authentication evidence establishes `auth`; that case retains 403. Conflicting observed
statuses have no single status to report. No reason phrase, body, header, host, path, userinfo
or credential is returned from the diagnostic evidence.

For example, a 503 records:

```json
{ "transport": { "class": "http", "http_status": 503 } }
```

The existing 64 KiB native stderr bound and 300-second transfer timeout remain. Process-group
termination, quarantine and compare-and-swap rules remain: a failed transfer makes no retry,
promotes no received objects and leaves the destination ref unchanged. A class does not alter
the receipt disposition. `remote_ref_absent`, `objects_refused` and successful transfers omit
`transport`. Raw stderr is never returned or persisted, including for unclassified evidence.
