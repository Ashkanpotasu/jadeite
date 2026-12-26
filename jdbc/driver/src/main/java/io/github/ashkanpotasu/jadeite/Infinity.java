package io.github.ashkanpotasu.jadeite;

import java.sql.Date;
import java.sql.Timestamp;
import java.time.Instant;
import java.time.LocalDate;
import java.time.LocalDateTime;
import java.time.OffsetDateTime;
import java.time.ZonedDateTime;

/**
 * {@code infinity} i {@code -infinity} w datach (0.14.0), tak samo jak w sterowniku PostgreSQL: klasy {@code java.time} mają swoje
 * {@code MAX} i {@code MIN}, a {@code java.sql.Date} i {@code Timestamp} dwie umówione liczby milisekund.
 *
 * <p>Takiej wartości nie wolno przeliczać między strefami ani typami zwykłą drogą (wyszłaby poza zakres), więc każda zamiana
 * najpierw pyta {@link #of}. Metody szukające oddają {@code Object}, bo w Javie 17 {@code instanceof Infinity x} nie przyjmie
 * wyrażenia, które już ma typ {@code Infinity}.
 */
enum Infinity {
    POSITIVE(9_223_372_036_825_200_000L, LocalDate.MAX, LocalDateTime.MAX, OffsetDateTime.MAX, Instant.MAX),
    NEGATIVE(-9_223_372_036_832_400_000L, LocalDate.MIN, LocalDateTime.MIN, OffsetDateTime.MIN, Instant.MIN);

    private final long millis;
    final LocalDate date;
    final LocalDateTime dateTime;
    final OffsetDateTime offsetDateTime;
    final Instant instant;

    Infinity(long millis, LocalDate date, LocalDateTime dateTime, OffsetDateTime offsetDateTime, Instant instant) {
        this.millis = millis;
        this.date = date;
        this.dateTime = dateTime;
        this.offsetDateTime = offsetDateTime;
        this.instant = instant;
    }

    /** Nieskończoność, którą znaczy ta wartość, albo {@code null} przy zwykłej dacie i wszystkim innym. */
    static Object of(Object v) {
        if (v instanceof java.util.Date d) { // także Date i Timestamp z java.sql
            return d instanceof java.sql.Time ? null : d.getTime() == POSITIVE.millis ? POSITIVE : d.getTime() == NEGATIVE.millis ? NEGATIVE : null;
        }
        if (!(v instanceof java.time.temporal.Temporal)) {
            return null;
        }
        return POSITIVE.is(v) ? POSITIVE : NEGATIVE.is(v) ? NEGATIVE : null;
    }

    private boolean is(Object v) {
        if (v instanceof ZonedDateTime z) {
            return z.toLocalDateTime().equals(dateTime);
        }
        return v.equals(date) || v.equals(dateTime) || v.equals(offsetDateTime) || v.equals(instant);
    }

    static Object ofMicros(long us) {
        return us == Long.MAX_VALUE ? POSITIVE : us == Long.MIN_VALUE ? NEGATIVE : null;
    }

    static Object ofDays(int days) {
        return days == Integer.MAX_VALUE ? POSITIVE : days == Integer.MIN_VALUE ? NEGATIVE : null;
    }

    static Object parse(String s) {
        return switch (s.strip().toLowerCase(java.util.Locale.ROOT)) {
            case "infinity", "+infinity" -> POSITIVE;
            case "-infinity" -> NEGATIVE;
            default -> null;
        };
    }

    long micros() {
        return this == POSITIVE ? Long.MAX_VALUE : Long.MIN_VALUE;
    }

    int days() {
        return this == POSITIVE ? Integer.MAX_VALUE : Integer.MIN_VALUE;
    }

    String text() {
        return this == POSITIVE ? "infinity" : "-infinity";
    }

    Date sqlDate() {
        return new Date(millis);
    }

    Timestamp timestamp() {
        return new Timestamp(millis);
    }

    /** Ta sama nieskończoność w podanej klasie albo {@code null}, gdy klasa jej nie zna (np. {@code LocalTime}). */
    Object as(Class<?> type) {
        if (type == LocalDate.class) {
            return date;
        }
        if (type == LocalDateTime.class) {
            return dateTime;
        }
        if (type == OffsetDateTime.class) {
            return offsetDateTime;
        }
        if (type == ZonedDateTime.class) {
            return offsetDateTime.toZonedDateTime();
        }
        if (type == Instant.class) {
            return instant;
        }
        if (type == Date.class) {
            return sqlDate();
        }
        return type == Timestamp.class || type == java.util.Date.class ? timestamp() : null;
    }
}
