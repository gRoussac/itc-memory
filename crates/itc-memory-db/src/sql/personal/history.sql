SELECT (data - '_embeddings') || jsonb_build_object(
    'id', id, 'kind', kind, 'created_at', created_at, 'version', version,
    'current', current, 'changed_at', changed_at, 'recorded_at', changed_at, 'event_on', event_on,
    'due_on', due_on, 'links', links)
FROM personal_history
WHERE id = $1
ORDER BY version
