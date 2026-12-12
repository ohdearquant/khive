-- Postgres replaces SQLite char(10)/substr(content,-1)/char(...) with chr(10)/right(content,1)/btrim and casts SUM to bigint.
SELECT atom_id,
       SUM(CASE WHEN content = '' THEN 0
                ELSE length(content)
                     - length(replace(content, chr(10), ''))
                     + (CASE WHEN right(content, 1) = chr(10)
                             THEN 0 ELSE 1 END)
           END)::bigint AS body_lines
FROM {schema}.knowledge_sections
WHERE namespace = ?1
  AND atom_id IN (/* placeholders */)
  AND lower(replace(replace(btrim(section_type,
      chr(9) || chr(10) || chr(11) || chr(12) || chr(13) || chr(32) || chr(133) || chr(160) ||
      chr(5760) || chr(8192) || chr(8193) || chr(8194) || chr(8195) || chr(8196) || chr(8197) ||
      chr(8198) || chr(8199) || chr(8200) || chr(8201) || chr(8202) || chr(8232) || chr(8233) ||
      chr(8239) || chr(8287) || chr(12288)), '-', '_'), ' ', '_'))
      NOT IN ('references', 'reference', 'bibliography', 'related', 'see_also',
              'further_reading', 'citations', 'links', 'other', 'misc', 'miscellaneous', 'notes',
              'appendix')
GROUP BY atom_id
