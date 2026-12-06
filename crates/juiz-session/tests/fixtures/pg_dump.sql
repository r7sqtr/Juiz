--
-- PostgreSQL database dump
--

\restrict a1B2c3D4e5F6g7H8i9J0kLmNoPqRsTuVwXyZ0123456789AbCdEfGhIjKlMn

-- Dumped from database version 18.1 (Debian 18.1-1.pgdg13+2)
-- Dumped by pg_dump version 18.1

SET statement_timeout = 0;
SET lock_timeout = 0;
SET idle_in_transaction_session_timeout = 0;
SET transaction_timeout = 0;
SET client_encoding = 'UTF8';
SET standard_conforming_strings = on;
SELECT pg_catalog.set_config('search_path', '', false);
SET check_function_bodies = false;
SET xmloption = content;
SET client_min_messages = warning;
SET row_security = off;

--
-- Name: itest_fixture; Type: SCHEMA; Schema: -; Owner: juiz
--

CREATE SCHEMA itest_fixture;


ALTER SCHEMA itest_fixture OWNER TO juiz;

--
-- Name: status; Type: TYPE; Schema: itest_fixture; Owner: juiz
--

CREATE TYPE itest_fixture.status AS ENUM (
    'new',
    'it''s done'
);


ALTER TYPE itest_fixture.status OWNER TO juiz;

--
-- Name: touch(); Type: FUNCTION; Schema: itest_fixture; Owner: juiz
--

CREATE FUNCTION itest_fixture.touch() RETURNS trigger
    LANGUAGE plpgsql
    AS $_$
BEGIN
  -- a comment; with a semicolon
  NEW.note := coalesce(NEW.note, 'it''s $ fine; ok');
  RETURN NEW;
END;
$_$;


ALTER FUNCTION itest_fixture.touch() OWNER TO juiz;

SET default_tablespace = '';

SET default_table_access_method = heap;

--
-- Name: items; Type: TABLE; Schema: itest_fixture; Owner: juiz
--

CREATE TABLE itest_fixture.items (
    id integer NOT NULL,
    name text NOT NULL,
    note text,
    status itest_fixture.status DEFAULT 'new'::itest_fixture.status NOT NULL,
    tags text[],
    payload bytea
);


ALTER TABLE itest_fixture.items OWNER TO juiz;

--
-- Name: items_id_seq; Type: SEQUENCE; Schema: itest_fixture; Owner: juiz
--

CREATE SEQUENCE itest_fixture.items_id_seq
    AS integer
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


ALTER SEQUENCE itest_fixture.items_id_seq OWNER TO juiz;

--
-- Name: items_id_seq; Type: SEQUENCE OWNED BY; Schema: itest_fixture; Owner: juiz
--

ALTER SEQUENCE itest_fixture.items_id_seq OWNED BY itest_fixture.items.id;


--
-- Name: notes; Type: TABLE; Schema: itest_fixture; Owner: juiz
--

CREATE TABLE itest_fixture.notes (
    id integer NOT NULL,
    item_id integer,
    body text
);


ALTER TABLE itest_fixture.notes OWNER TO juiz;

--
-- Name: item_names; Type: VIEW; Schema: itest_fixture; Owner: juiz
--

CREATE VIEW itest_fixture.item_names AS
 SELECT id,
    name
   FROM itest_fixture.items;


ALTER VIEW itest_fixture.item_names OWNER TO juiz;

--
-- Name: items id; Type: DEFAULT; Schema: itest_fixture; Owner: juiz
--

ALTER TABLE ONLY itest_fixture.items ALTER COLUMN id SET DEFAULT nextval('itest_fixture.items_id_seq'::regclass);


--
-- Data for Name: items; Type: TABLE DATA; Schema: itest_fixture; Owner: juiz
--

COPY itest_fixture.items (id, name, note, status, tags, payload) FROM stdin;
1	Ann	tab\there and new\nline	new	{a,"b c"}	\\x00ff27
2	Bob; Semi	\N	it's done	\N	\N
3	日本語🦌	back\\slash \\. not the end	new	{}	\\x
\.


--
-- Data for Name: notes; Type: TABLE DATA; Schema: itest_fixture; Owner: juiz
--

COPY itest_fixture.notes (id, item_id, body) FROM stdin;
1	1	first
2	3	-- not a comment; really
\.


--
-- Name: items_id_seq; Type: SEQUENCE SET; Schema: itest_fixture; Owner: juiz
--

SELECT pg_catalog.setval('itest_fixture.items_id_seq', 3, true);


--
-- Name: items items_pkey; Type: CONSTRAINT; Schema: itest_fixture; Owner: juiz
--

ALTER TABLE ONLY itest_fixture.items
    ADD CONSTRAINT items_pkey PRIMARY KEY (id);


--
-- Name: notes notes_pkey; Type: CONSTRAINT; Schema: itest_fixture; Owner: juiz
--

ALTER TABLE ONLY itest_fixture.notes
    ADD CONSTRAINT notes_pkey PRIMARY KEY (id);


--
-- Name: items_name_idx; Type: INDEX; Schema: itest_fixture; Owner: juiz
--

CREATE INDEX items_name_idx ON itest_fixture.items USING btree (lower(name));


--
-- Name: items items_touch; Type: TRIGGER; Schema: itest_fixture; Owner: juiz
--

CREATE TRIGGER items_touch BEFORE INSERT ON itest_fixture.items FOR EACH ROW EXECUTE FUNCTION itest_fixture.touch();


--
-- Name: notes notes_item_id_fkey; Type: FK CONSTRAINT; Schema: itest_fixture; Owner: juiz
--

ALTER TABLE ONLY itest_fixture.notes
    ADD CONSTRAINT notes_item_id_fkey FOREIGN KEY (item_id) REFERENCES itest_fixture.items(id);


--
-- Name: TABLE items; Type: COMMENT; Schema: itest_fixture; Owner: juiz
--

COMMENT ON TABLE itest_fixture.items IS 'Items; with a semicolon';


--
-- PostgreSQL database dump complete
--

\unrestrict a1B2c3D4e5F6g7H8i9J0kLmNoPqRsTuVwXyZ0123456789AbCdEfGhIjKlMn

