SELECT count(*) AS present FROM sqlite_master WHERE (type = 'table' AND name IN ('comm_topic', 'comm_topic_member')) OR (type = 'index' AND name = 'comm_topic_member_current')
