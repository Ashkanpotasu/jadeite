package io.github.ashkanpotasu.jadeite;

import java.time.Instant;
import java.util.Objects;

/**
 * Do którego miejsca odtworzyć bazę w {@link JadeiteDriver#restore}: do końca archiwum WAL, do chwili, do numeru
 * transakcji ({@link JadeiteConnection#lastCommit()}) albo do nazwanego punktu ({@code pg_create_restore_point}).
 */
public final class RestoreTarget {
    final int kind;
    final long number;
    final String name;

    private RestoreTarget(int kind, long number, String name) {
        this.kind = kind;
        this.number = number;
        this.name = name;
    }

    /** Wszystko, co jest w archiwum. */
    public static RestoreTarget latest() {
        return new RestoreTarget(0, 0, null);
    }

    /**
     * Stan po ostatniej transakcji zatwierdzonej nie później niż {@code time} (dokładność do mikrosekundy).
     *
     * @throws IllegalArgumentException gdy chwila nie mieści się w mikrosekundach od 1970 w zakresie {@code long}
     *     (około ±292 tysięcy lat)
     */
    public static RestoreTarget time(Instant time) {
        Objects.requireNonNull(time, "time");
        long micros;
        try {
            micros = Math.addExact(Math.multiplyExact(time.getEpochSecond(), 1_000_000L), time.getNano() / 1000);
        } catch (ArithmeticException e) {
            throw new IllegalArgumentException("restore target time out of range: " + time, e);
        }
        return new RestoreTarget(1, micros, null);
    }

    /** Stan po transakcji o tym numerze. */
    public static RestoreTarget commit(long number) {
        if (number < 0) {
            throw new IllegalArgumentException("commit number must not be negative: " + number);
        }
        return new RestoreTarget(2, number, null);
    }

    /** Stan sprzed transakcji, która utworzyła punkt o tej nazwie (pierwszy taki punkt po kopii zapasowej). */
    public static RestoreTarget point(String name) {
        return new RestoreTarget(3, 0, Objects.requireNonNull(name, "name"));
    }

    @Override
    public String toString() {
        return switch (kind) {
            case 0 -> "latest";
            case 1 -> "time " + Instant.EPOCH.plusNanos(Math.multiplyExact(number, 1000L));
            case 2 -> "commit " + number;
            default -> "point " + name;
        };
    }
}
