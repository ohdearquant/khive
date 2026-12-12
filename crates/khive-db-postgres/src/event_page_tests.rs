use super::*;
use futures::StreamExt;

#[tokio::test]
async fn event_page_polls_only_through_the_first_row_over_budget() {
    let Some(url) = crate::cancel_tests::live_url() else {
        return;
    };
    let client = crate::connect::connect(&crate::connect::settings(&url).unwrap())
        .await
        .unwrap();
    // The first row fills the budget exactly. Its other text is a 32-byte
    // physical id and six labels. The rejected row need not have valid JSON.
    let labels = ["local", "v", "event", "chosen", "audit", "success"].concat();
    let content = "x".repeat(MAX_EVENT_PAGE_RAW_TEXT_BYTES - 32 - labels.len() - 2);
    let payload = serde_json::to_string(&content).unwrap();
    let sql = "SELECT lpad(i::text, 32, '0'), 'local', 'v', 'event', 'chosen', 'audit', 'success',
                      CASE WHEN i = 1 THEN $1 ELSE '!' END, 1::bigint, NULL::bigint, 0::bigint,
                      NULL::text, NULL::text, NULL::text, NULL::text, i::bigint, NULL::bigint, NULL::text
               FROM generate_series(1, 4) AS ids(i) ORDER BY i";
    let rows = client
        .query_typed_raw(sql, [(&payload, Type::TEXT)])
        .await
        .unwrap();
    let mut pulled = 0;
    let page = collect_event_page(rows.inspect(|_| pulled += 1))
        .await
        .unwrap();
    assert_eq!(pulled, 2);
    assert_eq!(page.rows.len(), 1);
    assert_eq!(page.rows[0].event.id, Uuid::from_u128(1));
    assert_eq!(
        page.budget_stop,
        Some(EventOrderKey {
            physical_id: Uuid::from_u128(2).simple().to_string(),
            created_at_us: 2,
        })
    );
}
