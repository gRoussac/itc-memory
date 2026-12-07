WITH requested AS (
    SELECT $13::text::date AS as_of
),
selected AS (
    SELECT DISTINCT ON (v.record_id) v.*
    FROM personal_revisions v CROSS JOIN requested
    WHERE (
        requested.as_of IS NULL AND v.current
        AND (NOT $10 OR (
            (v.data->>'valid_from' IS NULL OR (v.data->>'valid_from')::date <= CURRENT_DATE)
            AND (v.data->>'valid_until' IS NULL OR CURRENT_DATE < (v.data->>'valid_until')::date)
        ))
    ) OR (
        requested.as_of IS NOT NULL
        AND COALESCE((v.data->>'valid_from')::date, (v.changed_at AT TIME ZONE 'UTC')::date) <= requested.as_of
        AND (v.data->>'valid_until' IS NULL OR requested.as_of < (v.data->>'valid_until')::date)
    )
    ORDER BY v.record_id, v.changed_at DESC, v.version DESC
),
visible AS (
    SELECT v.*
    FROM selected v
    WHERE $5 OR (
        v.data->>'sensitivity' IS DISTINCT FROM 'restricted'
        AND NOT EXISTS (
            SELECT 1 FROM personal_revisions latest
            WHERE latest.record_id = v.record_id AND latest.current
              AND latest.data->>'sensitivity' = 'restricted'
        )
    )
),
ranked AS (
    SELECT v.*, r.kind, row_number() OVER (
        PARTITION BY r.kind
        ORDER BY (v.data->>'priority')::integer DESC, v.changed_at DESC, v.record_id
    ) AS kind_rank
    FROM visible v JOIN personal_records r ON r.id = v.record_id
    WHERE ($1::text IS NULL OR v.search_document @@ websearch_to_tsquery('simple', $1))
      AND ($2::text IS NULL OR r.kind = $2)
      AND ($3::text IS NULL OR v.data->>'status' = $3)
      AND ($4::text IS NULL OR v.data->'tags' ? $4)
      AND (NOT $6 OR (r.kind = 'task' AND v.data->>'status' = 'active'
          AND (v.due_on IS NOT NULL OR (v.data->>'follow_up')::boolean)))
      AND ($7::uuid IS NULL OR EXISTS (
          SELECT 1 FROM personal_links l
          JOIN visible origin ON (origin.record_id, origin.version) = (l.record_id, l.version)
          JOIN visible target ON target.record_id = l.target_id
          WHERE (($7 = l.target_id AND r.id = l.record_id) OR
                 ($7 = l.record_id AND r.id = l.target_id))
            AND ($8::text IS NULL OR l.relation = $8)
      ))
      AND ($9::text IS NULL OR v.data->>'verification' = $9)
      AND (NOT $10 OR v.data->>'verification' <> 'inferred')
)
SELECT jsonb_build_object(
    'id', v.record_id, 'kind', v.kind, 'version', v.version,
    'title', v.data->>'title', 'body', v.data->>'body',
    'status', v.data->>'status', 'verification', v.data->>'verification',
    'sensitivity', v.data->>'sensitivity', 'priority', v.data->'priority',
    'tags', v.data->'tags', 'event_on', v.event_on, 'due_on', v.due_on,
    'provenance', v.data->'provenance', 'recorded_at', v.changed_at,
    'valid_from', v.data->'valid_from', 'valid_until', v.data->'valid_until')
FROM ranked v
ORDER BY CASE WHEN $10 AND $1 IS NULL THEN v.kind_rank END,
         CASE WHEN $6 THEN v.due_on END NULLS LAST,
         CASE WHEN $1 IS NOT NULL THEN ts_rank(v.search_document, websearch_to_tsquery('simple', $1)) END DESC,
         (v.data->>'priority')::integer DESC, v.changed_at DESC, v.record_id
LIMIT $11 OFFSET $12
