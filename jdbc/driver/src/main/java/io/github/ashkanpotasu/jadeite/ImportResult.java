package io.github.ashkanpotasu.jadeite;

import java.util.ArrayList;
import java.util.List;

/**
 * Wynik {@link JadeiteConnection#importDump}.
 *
 * @param statements   ile instrukcji wykonano
 * @param rows         ile wierszy wstawiły, zmieniły i usunęły
 * @param skippedCount ile instrukcji pominięto
 * @param skipped      pominięte instrukcje po kolei, najwyżej 1000 pierwszych
 */
public record ImportResult(long statements, long rows, long skippedCount, List<Skipped> skipped) {
    public ImportResult {
        skipped = List.copyOf(skipped);
    }

    /**
     * Instrukcja, której nie wykonano.
     *
     * @param line      linia skryptu (od 1)
     * @param statement początek instrukcji
     * @param sqlState  kod błędu albo {@code 00000}, gdy instrukcja nic by w Jadeite nie zmieniła (np. {@code GRANT})
     * @param reason    powód
     */
    public record Skipped(long line, String statement, String sqlState, String reason) {
        /** Czy to błąd, a nie instrukcja pominięta celowo. */
        public boolean isError() {
            return !sqlState.equals("00000");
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
