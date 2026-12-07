SELECT v.record_id, v.version, v.data->'_embeddings'->$3::text
FROM unnest($1::uuid[], $2::integer[]) AS requested(record_id, version)
JOIN personal_revisions v USING (record_id, version)
WHERE v.data->'_embeddings' ? $3
