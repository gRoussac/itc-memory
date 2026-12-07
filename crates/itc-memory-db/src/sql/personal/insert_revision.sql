INSERT INTO personal_revisions(record_id, version, data, event_on, due_on)
VALUES ($1, $2, $3, $4::text::date, $5::text::date)
