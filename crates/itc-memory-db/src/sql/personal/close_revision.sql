UPDATE personal_revisions SET current = false WHERE record_id = $1 AND version = $2 AND current
