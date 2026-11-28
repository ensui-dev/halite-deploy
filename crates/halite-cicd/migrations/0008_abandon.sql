-- An admin can give up on a lost job whose agent never reported back (it frees the
-- project for new jobs; the agent's own lock still refuses overlapping runs). Such a job
-- ends as 'broken' with who abandoned it.
ALTER TABLE jobs ADD COLUMN abandoned_by TEXT;
