-- W PostgreSQL byłoby tu "code CHAR(1)" i "weight REAL"; Jadeite nie ma jeszcze tych typów (JadeiteDialect
-- tworzy w ich miejsce varchar(1) i float(53)).
CREATE SEQUENCE event_seq START WITH 1 INCREMENT BY 50;

CREATE TABLE event (
    id          BIGINT PRIMARY KEY,
    kind        SMALLINT CHECK (kind BETWEEN 0 AND 2),
    starts      TIMESTAMP(6),
    doors       TIME(0),
    announced   TIMESTAMP(6) WITH TIME ZONE,
    length      NUMERIC(21, 0),
    rating      DOUBLE PRECISION NOT NULL,
    weight      DOUBLE PRECISION,
    seats       SMALLINT,
    code        VARCHAR(1) NOT NULL,
    description TEXT,
    poster      BYTEA,
    thumbnail   BYTEA,
    city        VARCHAR(255),
    street      VARCHAR(255)
);

CREATE TABLE event_label (
    event_id BIGINT NOT NULL REFERENCES event (id),
    label    VARCHAR(255),
    UNIQUE (event_id, label)
);
