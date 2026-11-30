-- 0005_attachments.sql - files attached to a note.
--
-- notes.attachments is a JSON array of {"name", "file", "size"} objects. The
-- files live in the "attachments" folder next to the database, named by their
-- SHA-256; they are never deleted, so undo can always bring an attachment back.

ALTER TABLE notes ADD COLUMN attachments TEXT NOT NULL DEFAULT '[]'
    CHECK (json_valid(attachments) AND json_type(attachments) = 'array');
