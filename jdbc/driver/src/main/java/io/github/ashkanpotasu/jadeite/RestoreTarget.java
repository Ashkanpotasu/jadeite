package io.github.ashkanpotasu.jadeite;

import java.time.Instant;
import java.util.Objects;

/**
 * Target point for point-in-time recovery in {@link JadeiteDriver#restore}: the end of the WAL archive,
 * a timestamp, a commit number ({@link JadeiteConnection#lastCommit()}), or a named restore point
 * created with {@code pg_create_restore_point}.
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

    /**
     * Recovers all transactions available in the WAL archive.
     *
     * @return a target representing the latest archived transaction
     */
    public static RestoreTarget latest() {
        return new RestoreTarget(0, 0, null);
    }

    /**
     * Recovers to the last transaction committed at or before {@code time} (microsecond precision).
     *
     * @param time target timestamp (non-null)
     * @return a timestamp-based recovery target
     * @throws IllegalArgumentException if {@code time} overflows signed 64-bit microseconds from the Unix epoch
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

    /**
     * Recovers up to and including the transaction with the given commit number.
     *
     * @param number non-negative commit number
     * @return a commit-based recovery target
     * @throws IllegalArgumentException if {@code number} is negative
     */
    public static RestoreTarget commit(long number) {
        if (number < 0) {
            throw new IllegalArgumentException("commit number must not be negative: " + number);
        }
        return new RestoreTarget(2, number, null);
    }

    /**
     * Recovers to just before the transaction that created the named restore point
     * (the first matching point after the backup).
     *
     * @param name restore point name (non-null)
     * @return a named restore-point recovery target
     */
    public static RestoreTarget point(String name) {
        return new RestoreTarget(3, 0, Objects.requireNonNull(name, "name"));
    }

    @Override
    public boolean equals(Object o) {
        if (this == o) {
            return true;
        }
        return o instanceof RestoreTarget other
                && kind == other.kind
                && number == other.number
                && Objects.equals(name, other.name);
    }

    @Override
    public int hashCode() {
        return Objects.hash(kind, number, name);
    }

    @Override
    public String toString() {
        return switch (kind) {
            case 0 -> "latest";
            case 1 -> "time " + Instant.ofEpochSecond(Math.floorDiv(number, 1_000_000L), Math.floorMod(number, 1_000_000L) * 1_000L);
            case 2 -> "commit " + number;
            default -> "point " + name;
        };
    }
}
