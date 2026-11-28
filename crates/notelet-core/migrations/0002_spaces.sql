-- notelet: spaces. Three tables; this is the shape they have from here on.
--
--   spaces     id (a surrogate that never changes), name (unique, renamable).
--              The CHECK repeats the rule of `SpaceName` in the core:
--              [a-z0-9][a-z0-9-]{0,31}. The core decides what a name is; the
--              CHECK only keeps a hand-written row honest.
--   notes      one row per (space_id, path): the live body, its version, and
--              who wrote it. `space_id` leads the primary key.
--   revisions  one row per (space_id, path, version): every body a `put`
--              replaced or a `delete` removed. `space_id` leads the key.
--
-- A note and its revisions belong to exactly one space. Removing a space
-- removes both (ON DELETE CASCADE). The note stays keyed by its natural key,
-- the path, inside its space: the path is the identity of a note, not an
-- attribute that changes, and revisions are found by path after a delete.
-- The space is the one thing with a surrogate id, because its name can change.
--
-- `space_id` has NO default. A statement that forgets the space must fail
-- loudly, not land in some space by accident. (The default below exists only
-- while the existing rows are given their space, and is dropped at the end of
-- this file.) In SQL text the `space_id = $n` condition on every statement
-- that touches `notes` or `revisions` is discipline, not structure; the
-- contract test of the core is what guards it.
--
-- Every note and revision that exists before this migration goes into the
-- space `default`. Rename it afterwards (`Spaces::rename`) to what it is.
-- This migration cannot be undone, and a binary from before it does not run
-- on the schema it leaves. 0001 is history and is not edited.

CREATE TABLE spaces (
    id    bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    name  text   NOT NULL UNIQUE CHECK (name ~ '^[a-z0-9][a-z0-9-]{0,31}$')
);

-- The first identity value of a table made a few lines ago is 1, so the
-- default below names this row. Were that ever wrong, the foreign keys added
-- next would refuse the rows instead of filing them under another space.
INSERT INTO spaces (name) VALUES ('default');

ALTER TABLE notes
    ADD COLUMN space_id bigint NOT NULL DEFAULT 1
        REFERENCES spaces (id) ON DELETE CASCADE;
ALTER TABLE notes
    DROP CONSTRAINT notes_pkey,
    ADD PRIMARY KEY (space_id, path);
ALTER TABLE notes ALTER COLUMN space_id DROP DEFAULT;

ALTER TABLE revisions
    ADD COLUMN space_id bigint NOT NULL DEFAULT 1
        REFERENCES spaces (id) ON DELETE CASCADE;
ALTER TABLE revisions
    DROP CONSTRAINT revisions_pkey,
    ADD PRIMARY KEY (space_id, path, version);
ALTER TABLE revisions ALTER COLUMN space_id DROP DEFAULT;

-- prefix listing (`path LIKE 'projects/x/%'`) inside one space, and the
-- listing by update time; the primary key serves the keyset paging by path
DROP INDEX notes_path_prefix;
DROP INDEX notes_updated_at;
CREATE INDEX notes_space_path_prefix ON notes (space_id, path text_pattern_ops);
CREATE INDEX notes_space_updated_at  ON notes (space_id, updated_at);
