-- 0003 · Vocabulary USED (13 §3.3.3, ADR "Vocabulary USED and CSV import").
-- `history_search_rows.terms_text` (empty until now) holds the ids of the terms that
-- changed the take's latest version, space-separated; the migration runner backfills it
-- in Rust after this file. History search matches raw and final text only.
SELECT 1;
