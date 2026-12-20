ALTER TABLE paper_annotations ADD COLUMN comment TEXT NOT NULL DEFAULT '';
ALTER TABLE paper_anchors ADD COLUMN comment TEXT NOT NULL DEFAULT '';
ALTER TABLE paper_anchors ADD COLUMN color TEXT;
-- Preserve stable links in notes, evidence and matrix cells when a mark is cleared.
ALTER TABLE paper_anchors ADD COLUMN hidden INTEGER NOT NULL DEFAULT 0 CHECK(hidden IN (0,1));
