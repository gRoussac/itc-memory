-- Personal memory records and versioned links (moved out of initial_schema.sql)
CREATE TABLE IF NOT EXISTS personal_records (
    id uuid PRIMARY KEY,
    kind text NOT NULL CHECK (kind IN (
        'fact', 'preference', 'circumstance', 'event', 'decision', 'objective',
        'task', 'observation', 'inference', 'person', 'relationship', 'project'
    )),
    created_at timestamptz NOT NULL DEFAULT clock_timestamp()
);

CREATE TABLE IF NOT EXISTS personal_revisions (
    record_id uuid NOT NULL REFERENCES personal_records(id) ON DELETE CASCADE,
    version integer NOT NULL CHECK (version > 0),
    current boolean NOT NULL DEFAULT true,
    changed_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    data jsonb NOT NULL,
    event_on date,
    due_on date,
    search_document tsvector GENERATED ALWAYS AS (
        to_tsvector('simple', (data->>'title') || ' ' || (data->>'body') || ' ' || (data->>'tags'))
    ) STORED,
    PRIMARY KEY (record_id, version)
);

CREATE UNIQUE INDEX IF NOT EXISTS personal_one_current ON personal_revisions (record_id) WHERE current;
CREATE INDEX IF NOT EXISTS personal_search ON personal_revisions USING gin (search_document) WHERE current;

CREATE TABLE IF NOT EXISTS personal_links (
    record_id uuid NOT NULL,
    version integer NOT NULL,
    target_id uuid NOT NULL REFERENCES personal_records(id) ON DELETE CASCADE,
    relation text NOT NULL,
    PRIMARY KEY (record_id, version, target_id, relation),
    FOREIGN KEY (record_id, version) REFERENCES personal_revisions(record_id, version) ON DELETE CASCADE,
    CHECK (record_id <> target_id)
);

CREATE INDEX IF NOT EXISTS personal_links_by_target ON personal_links (target_id);

CREATE OR REPLACE VIEW personal_history AS
SELECT r.id, r.kind, r.created_at, v.version, v.current, v.changed_at, v.data,
       v.event_on, v.due_on, v.search_document,
       COALESCE((
           SELECT jsonb_agg(jsonb_build_object('target', l.target_id, 'relation', l.relation)
                            ORDER BY l.target_id, l.relation)
           FROM personal_links l WHERE (l.record_id, l.version) = (r.id, v.version)
       ), '[]'::jsonb) AS links
FROM personal_records r JOIN personal_revisions v ON v.record_id = r.id;
