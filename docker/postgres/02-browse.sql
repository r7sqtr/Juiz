CREATE TABLE numbers (n integer PRIMARY KEY);
INSERT INTO numbers SELECT g FROM generate_series(0, 999) AS g;

CREATE TABLE order_items (
  order_id integer NOT NULL,
  line_no integer NOT NULL,
  sku varchar(20) NOT NULL DEFAULT 'none',
  PRIMARY KEY (order_id, line_no)
);
INSERT INTO order_items VALUES (1, 1, 'A-1'), (1, 2, 'A-2'), (2, 1, 'B-1');

CREATE TABLE filter_samples (
  id integer PRIMARY KEY,
  label text
);
INSERT INTO filter_samples VALUES
  (1, 'it''s'), (2, 'back\slash'), (3, '100%'), (4, 'under_score'), (5, 'plain'), (6, NULL);

CREATE TABLE "odd""name" (
  id integer PRIMARY KEY,
  "it's" text
);
INSERT INTO "odd""name" VALUES (1, 'x');

CREATE VIEW v_edit_samples AS SELECT id, label FROM edit_samples WHERE id > 1;

CREATE FUNCTION add_one(x integer) RETURNS integer LANGUAGE sql IMMUTABLE AS $$ SELECT x + 1 $$;

CREATE PROCEDURE noop_procedure() LANGUAGE plpgsql AS $$ BEGIN END $$;

CREATE SCHEMA other_schema;
CREATE TABLE other_schema.other_things (id integer PRIMARY KEY);
