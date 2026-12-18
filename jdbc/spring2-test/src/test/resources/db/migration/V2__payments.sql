CREATE TABLE payment (
    id          BIGINT PRIMARY KEY,
    amount      NUMERIC(19, 2),
    customer_id BIGINT NOT NULL REFERENCES customer (id)
);
CREATE TABLE card_payment (
    id     BIGINT PRIMARY KEY REFERENCES payment (id),
    number VARCHAR(255)
);
CREATE TABLE transfer_payment (
    id   BIGINT PRIMARY KEY REFERENCES payment (id),
    iban VARCHAR(255)
);
