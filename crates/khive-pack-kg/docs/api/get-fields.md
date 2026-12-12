# Selecting fields with `get`

Use `get(id="3f2a9c1e", fields=["name","tags"])` to request a subset of an entity, note
or edge. The result includes the full `id` and `kind` plus each requested top-level field.
An absent optional value is null. Omit `fields` for the full record. Null, empty or
duplicate selections, unknown fields, nested paths, `parse_content=true` and nonempty
`hydrate` are refused with a projection. The `attachments` field selects metadata only.

All three kinds support `id`, `kind`, `namespace`, `created_at`, `updated_at` and `deleted_at`.
Entities and notes also support `name`, `properties`, `tags`, `version` and `attachments`.

- Entities also expose `entity_type`, `description`, `merged_into`, `merge_event_id`,
  `content_ref`, `aliases` and `redirected_from`.
- Notes also expose `content`, `display_name`, `status`, `lifecycle`, `salience`,
  `decay_factor`, `expires_at` and `key`.
- Edges also expose `source_id`, `target_id`, `relation`, `weight`, `metadata`,
  `target_backend` and `annotations`.
