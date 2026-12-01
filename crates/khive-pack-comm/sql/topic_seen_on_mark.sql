-- Marking a forum post's inbound copy read moves the reader's current membership row to that
-- post's number when that is higher. It runs in the atomic unit that writes the mark, ahead of the
-- mark, and changes a row only while the copy is the reader's unread inbound copy of that post and
-- the number is one the topic has reached.
UPDATE comm_topic_member
SET seen_number = MAX(seen_number, ?3)
WHERE topic_id = ?2
  AND actor = ?4
  AND left_at IS NULL
  AND ?3 <= (SELECT last_number FROM comm_topic WHERE id = ?2 AND namespace = ?5)
  AND EXISTS (
    SELECT 1 FROM notes
    WHERE id = ?1
      AND namespace = ?5
      AND kind = 'message'
      AND deleted_at IS NULL
      AND json_valid(properties)
      AND COALESCE(json_type(properties, '$.read'), '') <> 'true'
      AND json_extract(properties, '$.direction') = 'inbound'
      AND json_type(properties, '$.to_actor') = 'text'
      AND json_extract(properties, '$.to_actor') = ?4
      AND json_type(properties, '$.topic.id') = 'text'
      AND json_extract(properties, '$.topic.id') = ?2
      AND json_type(properties, '$.topic.number') = 'integer'
      AND json_extract(properties, '$.topic.number') = ?3
  )
