CREATE TABLE authors (
  id serial PRIMARY KEY,
  name text NOT NULL
);

CREATE TABLE books (
  id serial PRIMARY KEY,
  author_id integer NOT NULL,
  title text NOT NULL,
  CONSTRAINT books_author_fk FOREIGN KEY (author_id) REFERENCES authors (id) ON DELETE CASCADE,
  CONSTRAINT books_title_unique UNIQUE (author_id, title)
);
CREATE INDEX books_title_index ON books (title);
COMMENT ON COLUMN books.title IS 'display title';

CREATE FUNCTION trim_title() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  NEW.title := btrim(NEW.title);
  RETURN NEW;
END
$$;
CREATE TRIGGER books_trim_title BEFORE INSERT ON books FOR EACH ROW EXECUTE FUNCTION trim_title();

INSERT INTO authors (name) VALUES ('Ann'), ('Ben');
INSERT INTO books (author_id, title) VALUES (1, '  First  '), (2, 'Second');
