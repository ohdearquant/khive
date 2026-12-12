#[tokio::test]
async fn get_supports_byte_range() {
    let (registry, _rt, _dir) = build_registry();

    let payload = b"0123456789".to_vec();
    let put = registry
        .dispatch(
            "blob.put",
            serde_json::json!({ "bytes": BASE64.encode(&payload) }),
        )
        .await
        .expect("blob.put dispatches");
    let content_ref = put["content_ref"].as_str().unwrap().to_string();

    let get = registry
        .dispatch(
            "blob.get",
            serde_json::json!({ "content_ref": content_ref, "range": { "offset": 3, "length": 4 } }),
        )
        .await
        .expect("ranged blob.get dispatches");
    let sliced = BASE64.decode(get["bytes"].as_str().unwrap()).unwrap();
    assert_eq!(sliced, b"3456");
    assert_eq!(get["range"]["offset"], 3);
    assert_eq!(get["range"]["length"], 4);
}

#[tokio::test]
async fn stat_on_unknown_ref_reports_not_existing() {
    let (registry, _rt, _dir) = build_registry();
    let unknown_ref = "a".repeat(64);

    let stat = registry
        .dispatch(
            "blob.stat",
            serde_json::json!({ "content_ref": unknown_ref }),
        )
        .await
        .expect("blob.stat dispatches for an absent ref");
    assert_eq!(stat["exists"], false);
}

#[tokio::test]
async fn get_on_unknown_ref_errors_not_found() {
    let (registry, _rt, _dir) = build_registry();
    let unknown_ref = "b".repeat(64);

    let err = registry
        .dispatch(
            "blob.get",
            serde_json::json!({ "content_ref": unknown_ref }),
        )
        .await
        .unwrap_err();
    assert!(
        err.to_string().to_lowercase().contains("not found"),
        "expected a not-found error, got: {err}"
    );
}

#[tokio::test]
async fn put_rejects_missing_bytes() {
    let (registry, _rt, _dir) = build_registry();

    let err = registry
        .dispatch("blob.put", serde_json::json!({}))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("missing field `bytes`"));
}

// Security regression guard: `path` was removed from `blob.put` because reading
// a server-local file is an exfiltration surface for any caller reaching the
// verb. A `path` field is rejected by name before any store or file access.
#[tokio::test]
async fn put_does_not_read_a_server_local_path() {
    let (registry, _rt, _dir) = build_registry();

    let mut src = tempfile::NamedTempFile::new().expect("named temp file");
    use std::io::Write as _;
    src.write_all(b"secret-bytes-that-must-not-be-read")
        .expect("write temp file");

    let err = registry
        .dispatch(
            "blob.put",
            serde_json::json!({ "path": src.path().to_str().unwrap() }),
        )
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("unknown field `path`"),
        "path-only put must fail as an unknown argument, got: {err}"
    );
}

#[tokio::test]
async fn get_rejects_malformed_content_ref() {
    let (registry, _rt, _dir) = build_registry();

    let err = registry
        .dispatch(
            "blob.get",
            serde_json::json!({ "content_ref": "not-a-ref" }),
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("invalid content_ref"));
}

#[tokio::test]
async fn stat_reports_size_without_a_corrupt_field_for_a_present_object() {
    let (registry, _rt, _dir) = build_registry();

    let payload = b"stat must not hydrate this".to_vec();
    let put = registry
        .dispatch(
            "blob.put",
            serde_json::json!({ "bytes": BASE64.encode(&payload) }),
        )
        .await
        .expect("blob.put dispatches");
    let content_ref = put["content_ref"].as_str().unwrap().to_string();

    let stat = registry
        .dispatch(
            "blob.stat",
            serde_json::json!({ "content_ref": content_ref }),
        )
        .await
        .expect("blob.stat dispatches");
    assert_eq!(stat["exists"], true);
    assert_eq!(stat["size"], payload.len());
    assert!(
        stat.get("corrupt").is_none(),
        "stat answers existence+size from BlobStore::size only, never hydrates bytes to \
         digest-verify: {stat:?}"
    );
}

#[tokio::test]
async fn stat_reports_absent_for_an_unknown_ref() {
    let (registry, _rt, _dir) = build_registry();
    let unknown_ref = "9".repeat(64);

    let stat = registry
        .dispatch(
            "blob.stat",
            serde_json::json!({ "content_ref": unknown_ref }),
        )
        .await
        .expect("blob.stat dispatches for an absent ref");
    assert_eq!(stat["exists"], false);
    assert!(stat.get("size").is_none());
}

#[tokio::test]
async fn get_returns_utf8_text_and_preserves_default_base64() {
    let (registry, _rt, _dir) = build_registry();
    let text = "café 🦊\nsecond line\r\nlast";
    let put = registry
        .dispatch(
            "blob.put",
            serde_json::json!({ "bytes": BASE64.encode(text.as_bytes()) }),
        )
        .await
        .unwrap();
    let content_ref = put["content_ref"].as_str().unwrap();

    let result = registry
        .dispatch(
            "blob.get",
            serde_json::json!({ "content_ref": content_ref, "as": "text" }),
        )
        .await
        .unwrap();
    assert_eq!(result["text"], text);
    assert_eq!(result["size"], text.len());
    assert!(result.get("bytes").is_none());
    assert!(result.get("line_range").is_none());
    assert!(result.get("char_range").is_none());

    let result = registry
        .dispatch(
            "blob.get",
            serde_json::json!({ "content_ref": content_ref }),
        )
        .await
        .unwrap();
    assert_eq!(
        BASE64.decode(result["bytes"].as_str().unwrap()).unwrap(),
        text.as_bytes()
    );
    assert_eq!(result["size"], text.len());
    assert!(result.get("text").is_none());
}

#[tokio::test]
async fn get_text_ranges_count_lines_and_unicode_characters() {
    let (registry, _rt, _dir) = build_registry();
    let text = "first\ncafé 🦊\r\n終わり";
    let put = registry
        .dispatch(
            "blob.put",
            serde_json::json!({ "bytes": BASE64.encode(text.as_bytes()) }),
        )
        .await
        .unwrap();
    let content_ref = put["content_ref"].as_str().unwrap();

    let line = registry
        .dispatch(
            "blob.get",
            serde_json::json!({ "content_ref": content_ref, "as": "text", "line_range": { "offset": 1, "length": 1 } }),
        )
        .await
        .unwrap();
    assert_eq!(line["text"], "café 🦊\r\n");
    assert_eq!(
        line["line_range"],
        serde_json::json!({ "offset": 1, "length": 1 })
    );
    assert_eq!(line["size"], text.len());

    let chars = registry
        .dispatch(
            "blob.get",
            serde_json::json!({ "content_ref": content_ref, "as": "text", "char_range": { "offset": 9, "length": 4 } }),
        )
        .await
        .unwrap();
    assert_eq!(chars["text"], "é 🦊\r");
    assert_eq!(
        chars["char_range"],
        serde_json::json!({ "offset": 9, "length": 4 })
    );

    let combined = registry
        .dispatch(
            "blob.get",
            serde_json::json!({ "content_ref": content_ref, "as": "text", "line_range": { "offset": 1, "length": 1 }, "char_range": { "offset": 3, "length": 3 } }),
        )
        .await
        .unwrap();
    assert_eq!(combined["text"], "é 🦊");
    assert_eq!(
        combined["line_range"],
        serde_json::json!({ "offset": 1, "length": 1 })
    );
    assert_eq!(
        combined["char_range"],
        serde_json::json!({ "offset": 3, "length": 3 })
    );

    let tail = registry
        .dispatch(
            "blob.get",
            serde_json::json!({ "content_ref": content_ref, "as": "text", "line_range": { "offset": 2, "length": 99 }, "char_range": { "offset": 1 } }),
        )
        .await
        .unwrap();
    assert_eq!(tail["text"], "わり");
    assert_eq!(
        tail["line_range"],
        serde_json::json!({ "offset": 2, "length": 1 })
    );
    assert_eq!(
        tail["char_range"],
        serde_json::json!({ "offset": 1, "length": 2 })
    );
}

#[tokio::test]
async fn get_text_ranges_handle_empty_text_and_boundaries() {
    let (registry, _rt, _dir) = build_registry();
    for (text, line_count, char_count) in [("", 0, 0), ("a\n", 1, 2), ("a\n\n", 2, 3)] {
        let put = registry
            .dispatch(
                "blob.put",
                serde_json::json!({ "bytes": BASE64.encode(text.as_bytes()) }),
            )
            .await
            .unwrap();
        let content_ref = put["content_ref"].as_str().unwrap();
        for (field, offset) in [("line_range", line_count), ("char_range", char_count)] {
            let mut args = serde_json::json!({ "content_ref": content_ref, "as": "text" });
            args[field] = serde_json::json!({ "offset": offset });
            let result = registry.dispatch("blob.get", args).await.unwrap();
            assert_eq!(result["text"], "");
            assert_eq!(
                result[field],
                serde_json::json!({ "offset": offset, "length": 0 })
            );

            let mut args = serde_json::json!({ "content_ref": content_ref, "as": "text" });
            args[field] = serde_json::json!({ "offset": offset + 1 });
            let error = registry.dispatch("blob.get", args).await.unwrap_err();
            assert!(error.to_string().contains("offset"), "{error}");
        }
    }
}

#[tokio::test]
async fn get_text_rejects_invalid_utf8_even_outside_the_selected_range() {
    let (registry, _rt, _dir) = build_registry();
    let put = registry
        .dispatch(
            "blob.put",
            serde_json::json!({ "bytes": BASE64.encode(b"valid\n\xff") }),
        )
        .await
        .unwrap();
    let content_ref = put["content_ref"].as_str().unwrap();
    for args in [
        serde_json::json!({ "content_ref": content_ref, "as": "text" }),
        serde_json::json!({ "content_ref": content_ref, "as": "text", "line_range": { "offset": 0, "length": 1 } }),
        serde_json::json!({ "content_ref": content_ref, "as": "text", "char_range": { "offset": 0, "length": 1 } }),
    ] {
        let error = registry.dispatch("blob.get", args).await.unwrap_err();
        assert!(
            error.to_string().to_lowercase().contains("utf-8"),
            "{error}"
        );
    }
    let result = registry
        .dispatch(
            "blob.get",
            serde_json::json!({ "content_ref": content_ref }),
        )
        .await
        .unwrap();
    assert_eq!(
        BASE64.decode(result["bytes"].as_str().unwrap()).unwrap(),
        b"valid\n\xff"
    );
}
