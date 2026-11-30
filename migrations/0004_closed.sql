-- 0004_closed.sql - a done note may be "closed": finished without being done
-- (won't do, no longer needed). Closed implies status = 'done'; the command
-- layer keeps the two in step, and reopen clears both.

ALTER TABLE notes ADD COLUMN closed INTEGER NOT NULL DEFAULT 0
    CHECK (closed IN (0, 1));
