package io.github.ashkanpotasu.jadeite.benchmark;

import java.nio.file.Path;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.SQLException;
import java.sql.Statement;

/**
 * Bazy i ich ustawienia. Cache wszędzie 128 MiB. Tryb zwykły: ostatnie commity mogą zginąć przy utracie zasilania (Jadeite
 * {@code sync=normal}, SQLite WAL + {@code synchronous=NORMAL}); H2 domyślnie opóźnia zapis dziennika do 500 ms, więc może je stracić
 * także przy awarii samego procesu. Tryb trwały: commit czeka na dysk
 * (na macOS {@code F_FULLFSYNC}, którego SQLite używa dopiero z {@code fullfsync=1}); H2 nie ma takiego ustawienia.
 */
enum Target {
    JADEITE {
        @Override
        Connection open(Path dir, boolean durable) throws SQLException {
            return DriverManager.getConnection("jdbc:jadeite:" + dir.resolve("bench.jdt") + ";cachePages=32768;sync=" + (durable ? "full" : "normal"));
        }
    },
    H2 {
        @Override
        Connection open(Path dir, boolean durable) throws SQLException {
            return durable ? null : DriverManager.getConnection("jdbc:h2:file:" + dir.resolve("bench") + ";CACHE_SIZE=131072", "sa", "");
        }
    },
    SQLITE {
        @Override
        Connection open(Path dir, boolean durable) throws SQLException {
            Connection c = DriverManager.getConnection("jdbc:sqlite:" + dir.resolve("bench.sqlite"));
            try (Statement s = c.createStatement()) {
                s.execute("PRAGMA journal_mode=WAL");
                s.execute("PRAGMA synchronous=" + (durable ? "FULL" : "NORMAL"));
                s.execute("PRAGMA fullfsync=" + (durable ? 1 : 0));
                s.execute("PRAGMA cache_size=-131072");
            }
            return c;
        }

        @Override
        String idType() {
            return "INTEGER"; // klucz = rowid, jak zaleca SQLite
        }
    };

    /** Połączenie do bazy w katalogu; {@code null} = baza nie ma takiego trybu. */
    abstract Connection open(Path dir, boolean durable) throws SQLException;

    String idType() {
        return "BIGINT";
    }
}
