CREATE TYPE mood AS ENUM ('happy', 'sad');

CREATE TABLE type_samples (
  id integer PRIMARY KEY,
  c_smallint smallint,
  c_bigint bigint,
  c_numeric numeric(30, 10),
  c_double double precision,
  c_bool boolean,
  c_text text,
  c_bytea bytea,
  c_date date,
  c_timestamp timestamp(6),
  c_timestamptz timestamptz,
  c_interval interval,
  c_uuid uuid,
  c_jsonb jsonb,
  c_int_array integer[],
  c_text_array text[],
  c_inet inet,
  c_point point,
  c_tsrange tsrange,
  c_mood mood
);

INSERT INTO type_samples VALUES (
  1, -32768, 9223372036854775807, 12345678901234567890.0123456789, 1.5, true,
  '日本語テキスト🦌', '\x00ff10', '2026-11-17', '2026-11-17 12:34:56.789012',
  '2026-11-17 12:34:56+09', '1 year 2 mons 3 days 04:05:06', 'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11',
  '{"key": [1, 2, 3]}', '{1,2,3}', '{"a b",NULL,c}', '192.168.0.1/24', '(1.5,2)',
  '[2026-01-01 00:00,2026-12-31 23:59)', 'happy'
);

INSERT INTO type_samples (id) VALUES (2);

CREATE TABLE edit_samples (
  id serial PRIMARY KEY,
  label text NOT NULL
);
INSERT INTO edit_samples (label) VALUES ('one'), ('two'), ('three');
