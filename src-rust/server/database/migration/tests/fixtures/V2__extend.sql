ALTER TABLE sample ADD COLUMN note TEXT NOT NULL DEFAULT '';
CREATE INDEX sample_note ON sample(note);
