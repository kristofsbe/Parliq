-- 0002 · Retention (M4; 02b §Recovery and retention, ADR "retention job as built").
-- Renumber at merge if another branch took 0002; the content is independent.

-- Bounded retention passes: only takes that still hold audio are scanned, oldest first.
CREATE INDEX take_audio_expiry ON takes(accepted_at_ms, id)
    WHERE audio_state IN ('sealed', 'partial');

-- Pending purge keys (queued unlinks), oldest first. Rows stay after the unlink as
-- tombstones (rule 5: tombstone IDs remain non-reusable).
CREATE INDEX purge_pending ON purge_queue(created_at_ms, kind, entity_id)
    WHERE unlinked_at_ms IS NULL;

-- Rule 1/5: a deleted Take's ID never comes back, whichever late writer or startup
-- discovery tries (a lost-row spool reconciliation, a stale worker result).
CREATE TRIGGER take_tombstone_guard BEFORE INSERT ON takes
WHEN EXISTS (SELECT 1 FROM purge_queue WHERE kind = 'take' AND entity_id = NEW.id)
BEGIN
    SELECT RAISE(ABORT, 'parliq: tombstoned take');
END;

-- Rule 3: once audio is expired (or lost) it is gone; nothing reopens it.
CREATE TRIGGER audio_gone_guard BEFORE UPDATE OF audio_state ON takes
WHEN OLD.audio_state = 'gone' AND NEW.audio_state != 'gone'
BEGIN
    SELECT RAISE(ABORT, 'parliq: expired audio');
END;
