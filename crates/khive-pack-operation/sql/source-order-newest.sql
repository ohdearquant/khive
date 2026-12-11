SELECT namespace, version, digest, order_bytes
FROM {schema}.operation_source_orders
WHERE namespace = ?1
ORDER BY version DESC
LIMIT 1
