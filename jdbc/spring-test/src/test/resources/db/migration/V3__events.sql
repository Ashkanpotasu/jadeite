CREATE SEQUENCE event_seq START WITH 1 INCREMENT BY 50;

CREATE TYPE status AS ENUM ('DRAFT', 'PUBLISHED', 'CANCELLED');

CREATE TYPE venue AS (name VARCHAR(255), capacity INTEGER, opened TIMESTAMP(6));

CREATE TABLE event (
    id          BIGINT PRIMARY KEY,
    kind        SMALLINT CHECK (kind BETWEEN 0 AND 2),
    status      status,
    starts      TIMESTAMP(6),
    doors       TIME(0),
    announced   TIMESTAMP(6) WITH TIME ZONE,
    length      NUMERIC(21, 0),
    intermission INTERVAL SECOND(6),
    host        INET,
    broadcast   TIME(6) WITH TIME ZONE,
    rating      DOUBLE PRECISION NOT NULL,
    weight      REAL,
    seats       SMALLINT,
    legs        INTEGER GENERATED ALWAYS AS (seats * 2) STORED,
    code        CHAR(1) NOT NULL,
    description TEXT,
    poster      BYTEA,
    thumbnail   BYTEA,
    recording   BYTEA,
    transcript  TEXT,
    city        VARCHAR(255),
    street      VARCHAR(255),
    venue       venue,
    keywords    VARCHAR(255)[],
    speakers    VARCHAR(255)[],
    scores      INTEGER[]
);

CREATE TABLE event_label (
    event_id BIGINT NOT NULL REFERENCES event (id),
    label    VARCHAR(255),
    UNIQUE (event_id, label)
);

COMMENT ON TABLE event IS 'Wydarzenia';
COMMENT ON COLUMN event.rating IS 'Ocena; od 0 do 10';
