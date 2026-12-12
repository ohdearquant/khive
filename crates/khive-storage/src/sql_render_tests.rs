use super::*;

#[test]
fn basic_table_and_placeholders_render_in_both_dialects() {
    let sql = "SELECT id, name FROM {schema}.items WHERE namespace = ?1 AND status = ?2";
    assert_eq!(
        render_sql(sql, SqlDialect::Sqlite, None).expect("sqlite"),
        "SELECT id, name FROM items WHERE namespace = ?1 AND status = ?2"
    );
    assert_eq!(
        render_sql(sql, SqlDialect::Postgres, Some("kg_main")).expect("postgres"),
        "SELECT id, name FROM \"kg_main\".items WHERE namespace = $1 AND status = $2"
    );
}

#[test]
fn postgres_schema_name_doubles_embedded_quotes() {
    let sql = "SELECT * FROM {schema}.records WHERE id = ?1";
    assert_eq!(
        render_sql(sql, SqlDialect::Postgres, Some("tenant\"one")).expect("postgres"),
        "SELECT * FROM \"tenant\"\"one\".records WHERE id = $1"
    );
}

#[test]
fn single_quoted_literals_with_escaped_quotes_are_unchanged() {
    let sql = "SELECT 'don''t rewrite ?1, ?, ?0, {schema}.t or {schema}' FROM {schema}.items WHERE id = ?1";
    assert_eq!(
        render_sql(sql, SqlDialect::Sqlite, None).expect("sqlite"),
        "SELECT 'don''t rewrite ?1, ?, ?0, {schema}.t or {schema}' FROM items WHERE id = ?1"
    );
    assert_eq!(
        render_sql(sql, SqlDialect::Postgres, Some("pack_s")).expect("postgres"),
        "SELECT 'don''t rewrite ?1, ?, ?0, {schema}.t or {schema}' FROM \"pack_s\".items WHERE id = $1"
    );
}

#[test]
fn double_quoted_identifiers_with_escaped_quotes_are_unchanged() {
    let sql = "SELECT \"col\"\"?1?{schema}.x\" FROM {schema}.items WHERE \"k\" = ?1";
    assert_eq!(
        render_sql(sql, SqlDialect::Sqlite, None).expect("sqlite"),
        "SELECT \"col\"\"?1?{schema}.x\" FROM items WHERE \"k\" = ?1"
    );
    assert_eq!(
        render_sql(sql, SqlDialect::Postgres, Some("pack_s")).expect("postgres"),
        "SELECT \"col\"\"?1?{schema}.x\" FROM \"pack_s\".items WHERE \"k\" = $1"
    );
}

#[test]
fn line_comments_are_unchanged_in_both_dialects() {
    let sql = "-- ignore ?1, ?, ?0, {schema}.old, {schema}\nSELECT id FROM {schema}.items WHERE id = ?1 -- tail ?2 {schema}.end";
    assert_eq!(
        render_sql(sql, SqlDialect::Sqlite, None).expect("sqlite"),
        "-- ignore ?1, ?, ?0, {schema}.old, {schema}\nSELECT id FROM items WHERE id = ?1 -- tail ?2 {schema}.end"
    );
    assert_eq!(
        render_sql(sql, SqlDialect::Postgres, Some("pack_s")).expect("postgres"),
        "-- ignore ?1, ?, ?0, {schema}.old, {schema}\nSELECT id FROM \"pack_s\".items WHERE id = $1 -- tail ?2 {schema}.end"
    );
}

#[test]
fn nested_block_comments_are_unchanged_in_both_dialects() {
    let sql = "/* outer /* inner ?1 {schema}.a */ still outer ?2 ? {schema}.b {schema} /*/ nested */ */ SELECT id FROM {schema}.items WHERE id = ?1";
    assert_eq!(
        render_sql(sql, SqlDialect::Sqlite, None).expect("sqlite"),
        "/* outer /* inner ?1 {schema}.a */ still outer ?2 ? {schema}.b {schema} /*/ nested */ */ SELECT id FROM items WHERE id = ?1"
    );
    assert_eq!(
        render_sql(sql, SqlDialect::Postgres, Some("pack_s")).expect("postgres"),
        "/* outer /* inner ?1 {schema}.a */ still outer ?2 ? {schema}.b {schema} /*/ nested */ */ SELECT id FROM \"pack_s\".items WHERE id = $1"
    );
}

#[test]
fn string_literal_and_comment_preserve_tokens_while_live_sql_renders() {
    let sql = "\
-- keep ?1 and {schema}.commented
SELECT '{schema}.literal ?1', id
FROM {schema}.records
/* keep ?1 and {schema}.block */
WHERE id = ?1";
    assert_eq!(
        render_sql(sql, SqlDialect::Sqlite, None).expect("sqlite"),
        "\
-- keep ?1 and {schema}.commented
SELECT '{schema}.literal ?1', id
FROM records
/* keep ?1 and {schema}.block */
WHERE id = ?1"
    );
    assert_eq!(
        render_sql(sql, SqlDialect::Postgres, Some("kg_live")).expect("postgres"),
        "\
-- keep ?1 and {schema}.commented
SELECT '{schema}.literal ?1', id
FROM \"kg_live\".records
/* keep ?1 and {schema}.block */
WHERE id = $1"
    );
}

#[test]
fn twelve_placeholders_do_not_split_multidigit_indices() {
    let sql = "INSERT INTO {schema}.wide \
               (c1, c2, c3, c4, c5, c6, c7, c8, c9, c10, c11, c12) \
               VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12) \
               ON CONFLICT (c1) DO UPDATE SET c10 = ?10, c11 = ?11, c12 = ?12";
    assert_eq!(
        render_sql(sql, SqlDialect::Sqlite, None).expect("sqlite"),
        "INSERT INTO wide \
         (c1, c2, c3, c4, c5, c6, c7, c8, c9, c10, c11, c12) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12) \
         ON CONFLICT (c1) DO UPDATE SET c10 = ?10, c11 = ?11, c12 = ?12"
    );
    assert_eq!(
        render_sql(sql, SqlDialect::Postgres, Some("pack_wide")).expect("postgres"),
        "INSERT INTO \"pack_wide\".wide \
         (c1, c2, c3, c4, c5, c6, c7, c8, c9, c10, c11, c12) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12) \
         ON CONFLICT (c1) DO UPDATE SET c10 = $10, c11 = $11, c12 = $12"
    );
}

#[test]
fn dollar_quoted_trigger_body_survives_unchanged_in_both_dialects() {
    let unnamed = "\
CREATE OR REPLACE FUNCTION {schema}.guard_fn() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    -- keep ?1, ?, {schema}.audit and {schema} inside $$...$$
    IF NEW.id = '?1' THEN
        RAISE EXCEPTION 'blocked ?1 {schema}.audit';
    END IF;
    RETURN NEW;
END;
$$;
SELECT id FROM {schema}.events WHERE id = ?1";
    assert_eq!(
        render_sql(unnamed, SqlDialect::Sqlite, None).expect("sqlite"),
        "\
CREATE OR REPLACE FUNCTION guard_fn() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    -- keep ?1, ?, {schema}.audit and {schema} inside $$...$$
    IF NEW.id = '?1' THEN
        RAISE EXCEPTION 'blocked ?1 {schema}.audit';
    END IF;
    RETURN NEW;
END;
$$;
SELECT id FROM events WHERE id = ?1"
    );
    assert_eq!(
        render_sql(unnamed, SqlDialect::Postgres, Some("pack_s")).expect("postgres"),
        "\
CREATE OR REPLACE FUNCTION \"pack_s\".guard_fn() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    -- keep ?1, ?, {schema}.audit and {schema} inside $$...$$
    IF NEW.id = '?1' THEN
        RAISE EXCEPTION 'blocked ?1 {schema}.audit';
    END IF;
    RETURN NEW;
END;
$$;
SELECT id FROM \"pack_s\".events WHERE id = $1"
    );

    let tagged = "\
CREATE OR REPLACE FUNCTION {schema}.tagged_fn() RETURNS trigger LANGUAGE plpgsql AS $trig_1$
BEGIN
    PERFORM $$nested ?1 {schema}.inner$$;
    RAISE EXCEPTION 'keep ? and ?0 and {schema}';
END;
$trig_1$;
SELECT * FROM {schema}.events WHERE id = ?2";
    assert_eq!(
        render_sql(tagged, SqlDialect::Sqlite, None).expect("sqlite"),
        "\
CREATE OR REPLACE FUNCTION tagged_fn() RETURNS trigger LANGUAGE plpgsql AS $trig_1$
BEGIN
    PERFORM $$nested ?1 {schema}.inner$$;
    RAISE EXCEPTION 'keep ? and ?0 and {schema}';
END;
$trig_1$;
SELECT * FROM events WHERE id = ?2"
    );
    assert_eq!(
        render_sql(tagged, SqlDialect::Postgres, Some("pack_s")).expect("postgres"),
        "\
CREATE OR REPLACE FUNCTION \"pack_s\".tagged_fn() RETURNS trigger LANGUAGE plpgsql AS $trig_1$
BEGIN
    PERFORM $$nested ?1 {schema}.inner$$;
    RAISE EXCEPTION 'keep ? and ?0 and {schema}';
END;
$trig_1$;
SELECT * FROM \"pack_s\".events WHERE id = $2"
    );
}

#[test]
fn non_dollar_quote_dollar_signs_do_not_swallow_following_sql() {
    let sql = "SELECT col$a$b, $1 FROM {schema}.items WHERE id = ?2";
    assert_eq!(
        render_sql(sql, SqlDialect::Sqlite, None).expect("sqlite"),
        "SELECT col$a$b, $1 FROM items WHERE id = ?2"
    );
    assert_eq!(
        render_sql(sql, SqlDialect::Postgres, Some("s")).expect("postgres"),
        "SELECT col$a$b, $1 FROM \"s\".items WHERE id = $2"
    );
}

#[test]
fn bare_placeholder_is_refused_in_both_dialects() {
    for sql in [
        "SELECT * FROM {schema}.items WHERE id = ?",
        "SELECT * FROM {schema}.items WHERE id = ? AND active = 1",
        "SELECT payload ? 'key' FROM {schema}.items",
    ] {
        for (dialect, schema) in [
            (SqlDialect::Sqlite, None),
            (SqlDialect::Postgres, Some("s")),
        ] {
            let err = render_sql(sql, dialect, schema).expect_err("bare ? must fail");
            assert!(
                matches!(err, SqlRenderError::BarePlaceholder { .. }),
                "expected BarePlaceholder for {sql:?} ({dialect:?}), got {err:?}"
            );
        }
    }
}

#[test]
fn zero_placeholder_is_refused_in_both_dialects() {
    for sql in [
        "SELECT * FROM {schema}.items WHERE id = ?0",
        "SELECT * FROM {schema}.items WHERE id = ?00",
    ] {
        for (dialect, schema) in [
            (SqlDialect::Sqlite, None),
            (SqlDialect::Postgres, Some("s")),
        ] {
            let err = render_sql(sql, dialect, schema).expect_err("?0 must fail");
            assert!(
                matches!(err, SqlRenderError::ZeroPlaceholder { .. }),
                "expected ZeroPlaceholder for {sql:?} ({dialect:?}), got {err:?}"
            );
        }
    }
}

#[test]
fn unqualified_schema_placeholder_is_refused_in_both_dialects() {
    for sql in [
        "SELECT {schema}",
        "CREATE SCHEMA {schema}",
        "SELECT * FROM {schema} items",
    ] {
        for (dialect, schema) in [
            (SqlDialect::Sqlite, None),
            (SqlDialect::Postgres, Some("s")),
        ] {
            let err = render_sql(sql, dialect, schema).expect_err("unqualified {schema} must fail");
            assert!(
                matches!(err, SqlRenderError::UnqualifiedSchemaPlaceholder { .. }),
                "expected UnqualifiedSchemaPlaceholder for {sql:?} ({dialect:?}), got {err:?}"
            );
        }
    }
}

#[test]
fn missing_postgres_schema_is_refused_when_schema_placeholder_present() {
    let sql = "SELECT * FROM {schema}.items WHERE id = ?1";
    assert_eq!(
        render_sql(sql, SqlDialect::Postgres, None),
        Err(SqlRenderError::MissingSchema)
    );
    assert_eq!(
        render_sql(sql, SqlDialect::Postgres, Some("")),
        Err(SqlRenderError::MissingSchema)
    );
}

#[test]
fn unterminated_lexical_constructs_return_named_errors() {
    assert!(matches!(
        render_sql("SELECT 'unclosed", SqlDialect::Sqlite, None),
        Err(SqlRenderError::UnterminatedStringLiteral { offset: 7 })
    ));
    assert!(matches!(
        render_sql("SELECT \"unclosed", SqlDialect::Postgres, Some("s")),
        Err(SqlRenderError::UnterminatedQuotedIdentifier { offset: 7 })
    ));
    assert!(matches!(
        render_sql("/* outer /* inner */", SqlDialect::Postgres, Some("s")),
        Err(SqlRenderError::UnterminatedBlockComment { offset: 0 })
    ));
    assert!(matches!(
        render_sql("/*/", SqlDialect::Sqlite, None),
        Err(SqlRenderError::UnterminatedBlockComment { offset: 0 })
    ));
    assert!(matches!(
        render_sql("SELECT $tag$unclosed", SqlDialect::Postgres, Some("s")),
        Err(SqlRenderError::UnterminatedDollarQuote { offset: 7 })
    ));
}

#[test]
fn postgres_escape_strings_preserve_escaped_quotes_and_tokens_in_both_dialects() {
    for prefix in ["E", "e"] {
        let sql = format!(
            "SELECT {prefix}'it\\'s ''ok'' \\\\ ?1 {{schema}}.x -- comment' FROM {{schema}}.items WHERE id = ?1"
        );
        assert_eq!(
            render_sql(&sql, SqlDialect::Sqlite, None).expect("sqlite"),
            format!(
                "SELECT {prefix}'it\\'s ''ok'' \\\\ ?1 {{schema}}.x -- comment' FROM items WHERE id = ?1"
            )
        );
        assert_eq!(
            render_sql(&sql, SqlDialect::Postgres, Some("pack_s")).expect("postgres"),
            format!(
                "SELECT {prefix}'it\\'s ''ok'' \\\\ ?1 {{schema}}.x -- comment' FROM \"pack_s\".items WHERE id = $1"
            )
        );
    }

    // Escaped backslash immediately before the closing quote still closes the literal.
    let trailing_escaped_backslash = "SELECT E'a\\\\' FROM {schema}.items WHERE id = ?1";
    assert_eq!(
        render_sql(trailing_escaped_backslash, SqlDialect::Postgres, Some("s")).expect("postgres"),
        "SELECT E'a\\\\' FROM \"s\".items WHERE id = $1"
    );
}

#[test]
fn plain_single_quoted_literal_ending_in_backslash_still_ends_at_that_quote() {
    let sql = "SELECT 'a\\' FROM {schema}.items WHERE id = ?1";
    assert_eq!(
        render_sql(sql, SqlDialect::Sqlite, None).expect("sqlite"),
        "SELECT 'a\\' FROM items WHERE id = ?1"
    );
    assert_eq!(
        render_sql(sql, SqlDialect::Postgres, Some("pack_s")).expect("postgres"),
        "SELECT 'a\\' FROM \"pack_s\".items WHERE id = $1"
    );
}

#[test]
fn identifier_ending_in_e_is_not_an_escape_string_prefix() {
    let sql = "SELECT nameE'x', nameE'a\\' FROM {schema}.items WHERE id = ?1";
    assert_eq!(
        render_sql(sql, SqlDialect::Sqlite, None).expect("sqlite"),
        "SELECT nameE'x', nameE'a\\' FROM items WHERE id = ?1"
    );
    assert_eq!(
        render_sql(sql, SqlDialect::Postgres, Some("pack_s")).expect("postgres"),
        "SELECT nameE'x', nameE'a\\' FROM \"pack_s\".items WHERE id = $1"
    );

    let underscore_e = "SELECT _e'a\\' FROM {schema}.items WHERE id = ?1";
    assert_eq!(
        render_sql(underscore_e, SqlDialect::Postgres, Some("pack_s")).expect("postgres"),
        "SELECT _e'a\\' FROM \"pack_s\".items WHERE id = $1"
    );
}

#[test]
fn unterminated_escape_string_reports_opening_quote_offset() {
    for sql in [
        "SELECT E'unclosed",
        "SELECT E'it\\'s still open",
        "SELECT e'escaped quote\\'",
        "SELECT e'dangling backslash\\",
    ] {
        for (dialect, schema) in [
            (SqlDialect::Sqlite, None),
            (SqlDialect::Postgres, Some("s")),
        ] {
            assert_eq!(
                render_sql(sql, dialect, schema),
                Err(SqlRenderError::UnterminatedStringLiteral { offset: 8 }),
                "expected opening-quote offset 8 for {sql:?} ({dialect:?})"
            );
        }
    }
}
