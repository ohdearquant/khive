-- Marking a forum post's inbound copy read moves the reader's current membership row to that
-- post's number, in the statement that writes the mark. The trigger writes comm_topic_member and
-- nothing else; it never writes notes.
CREATE TRIGGER IF NOT EXISTS comm_topic_seen_on_mark
AFTER UPDATE OF properties ON notes
WHEN NEW.kind = 'message'
    AND json_valid(OLD.properties)
    AND json_valid(NEW.properties)
    AND COALESCE(json_type(OLD.properties, '$.read'), '') <> 'true'
    AND json_type(NEW.properties, '$.read') = 'true'
    AND json_type(NEW.properties, '$.topic.id') = 'text'
    AND json_extract(NEW.properties, '$.direction') = 'inbound'
    AND json_type(NEW.properties, '$.topic.number') = 'integer'
BEGIN
    UPDATE comm_topic_member
    SET seen_number = MAX(seen_number, json_extract(NEW.properties, '$.topic.number'))
    WHERE topic_id = json_extract(NEW.properties, '$.topic.id')
      AND actor = json_extract(NEW.properties, '$.to_actor')
      AND left_at IS NULL;
END
