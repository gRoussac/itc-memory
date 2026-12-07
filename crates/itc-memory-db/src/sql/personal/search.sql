SELECT jsonb_build_object(
    'id', r.id, 'kind', r.kind, 'version', v.version,
    'title', v.data->>'title', 'body', v.data->>'body',
    'status', v.data->>'status', 'verification', v.data->>'verification',
    'sensitivity', v.data->>'sensitivity', 'priority', v.data->'priority',
    'tags', v.data->'tags', 'event_on', v.event_on, 'due_on', v.due_on,
    'provenance', v.data->'provenance', 'recorded_at', v.changed_at,
    'valid_from', v.data->'valid_from', 'valid_until', v.data->'valid_until')
FROM personal_records r JOIN personal_revisions v ON v.record_id = r.id
CROSS JOIN (SELECT COALESCE($13::text::date, CASE WHEN $10 THEN CURRENT_DATE END) AS as_of) requested
WHERE v.current
  AND ($1::text IS NULL OR v.search_document @@ websearch_to_tsquery('simple', $1))
  AND ($2::text IS NULL OR r.kind = $2)
  AND ($3::text IS NULL OR v.data->>'status' = $3)
  AND ($4::text IS NULL OR v.data->'tags' ? $4)
  AND ($5 OR v.data->>'sensitivity' <> 'restricted')
  AND (NOT $6 OR (r.kind = 'task' AND v.data->>'status' = 'active'
      AND (v.due_on IS NOT NULL OR (v.data->>'follow_up')::boolean)))
  AND ($7::uuid IS NULL OR EXISTS (
      SELECT 1 FROM personal_links l
      JOIN personal_revisions origin ON (origin.record_id, origin.version) = (l.record_id, l.version)
      WHERE origin.current AND ($5 OR origin.data->>'sensitivity' <> 'restricted')
        AND (($7 = l.target_id AND r.id = l.record_id) OR
             ($7 = l.record_id AND r.id = l.target_id))
        AND ($8::text IS NULL OR l.relation = $8)
  ))
  AND ($9::text IS NULL OR v.data->>'verification' = $9)
  AND (NOT $10 OR v.data->>'verification' <> 'inferred')
  AND (requested.as_of IS NULL OR (
      (v.data->>'valid_from' IS NULL OR (v.data->>'valid_from')::date <= requested.as_of)
      AND (v.data->>'valid_until' IS NULL OR requested.as_of < (v.data->>'valid_until')::date)
  ))
ORDER BY CASE WHEN $6 THEN v.due_on END NULLS LAST,
         CASE WHEN $1 IS NOT NULL THEN ts_rank(v.search_document, websearch_to_tsquery('simple', $1)) END DESC,
         (v.data->>'priority')::integer DESC, v.changed_at DESC, r.id
LIMIT $11 OFFSET $12
