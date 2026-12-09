ALTER TABLE book ADD COLUMN pages INTEGER CHECK (pages > 0);

INSERT INTO tag (name) VALUES ('classic'), ('science-fiction'), ('poetry');
