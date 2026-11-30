WITH RECURSIVE spellings(model_key) AS (
    SELECT min(model_key) FROM main.vector_provenance
    UNION ALL
    SELECT (
        SELECT min(p.model_key) FROM main.vector_provenance AS p
        WHERE p.model_key > spellings.model_key
    )
    FROM spellings WHERE model_key IS NOT NULL
)
SELECT model_key FROM spellings WHERE typeof(model_key) = 'text'
