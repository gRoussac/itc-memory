UPDATE personal_revisions
SET data = jsonb_set(
    data, '{_embeddings}',
    COALESCE(data->'_embeddings', '{}'::jsonb) || jsonb_build_object($3::text, $4::jsonb)
)
WHERE record_id = $1 AND version = $2
