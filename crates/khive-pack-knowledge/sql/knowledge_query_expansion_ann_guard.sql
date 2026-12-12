SELECT
  (SELECT watermark FROM ann_consumer_watermark
   WHERE namespace = ?1 AND embedding_model = ?2 AND consumer = ?4) AS own,
  (/* min_watermark_subquery */ NULL) AS floor,
  EXISTS(SELECT 1 FROM ann_write_log
   WHERE namespace = ?1 AND embedding_model = ?2
     AND field = 'knowledge.atom' AND seq > ?3) AS newer
