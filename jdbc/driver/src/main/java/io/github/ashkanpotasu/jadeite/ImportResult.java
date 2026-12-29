package io.github.ashkanpotasu.jadeite;

import java.util.ArrayList;
import java.util.List;

/**
 * Summary returned by {@link JadeiteConnection#importDump}.
 *
 * @param statements   number of statements executed
 * @param rows         number of rows inserted, updated, or deleted
 * @param skippedCount total number of statements skipped
 * @param skipped      up to the first 1,000 skipped statements in order
 */
public record ImportResult(long statements, long rows, long skippedCount, List<Skipped> skipped) {
    public ImportResult {
        skipped = List.copyOf(skipped);
    }

    /**
     * A statement skipped during script import.
     *
     * @param line      1-based script line number
     * @param statement leading excerpt of the statement text
     * @param sqlState  SQLSTATE code, or {@code 00000} if intentionally ignored
     * @param reason    reason why the statement was skipped
     */
    public record Skipped(long line, String statement, String sqlState, String reason) {
        /**
         * Returns whether this entry represents an error rather than an intentionally ignored statement.
         *
         * @return {@code true} if {@code sqlState} is non-null and not {@code 00000}
         */
        public boolean isError() {
            return sqlState != null && !sqlState.equals("00000");
        }
    }

    static ImportResult read(Wire.Reader r) {
        long statements = r.readLong();
        long rows = r.readLong();
        long count = r.readLong();
        int n = r.readInt();
        if (n < 0 || n > r.remaining()) {
            throw new java.nio.BufferUnderflowException();
        }
        List<Skipped> skipped = new ArrayList<>(n);
        for (int i = 0; i < n; i++) {
            skipped.add(new Skipped(r.readLong(), r.readString(), r.readString(), r.readString()));
        }
        return new ImportResult(statements, rows, count, skipped);
    }
}
