package io.github.ashkanpotasu.jadeite.spring;

import io.github.ashkanpotasu.jadeite.JadeiteServer;
import java.io.IOException;
import java.io.UncheckedIOException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.sql.SQLException;

/**
 * Wspólny serwer TCP dla testów akceptacyjnych trybu serwerowego: jedna instancja na JVM, katalog baz
 * w {@code target/databases/tcp} (znika z {@code mvn clean}). Baza każdego testu leży w osobnym podkatalogu,
 * żeby kolejne przebiegi nie widziały cudzych danych.
 */
final class TcpServer {
    private static JadeiteServer server;
    private static Path baseDir;

    private TcpServer() {}

    /** Nowa baza w unikalnym podkatalogu katalogu serwera. */
    static synchronized String freshDatabase(String name) {
        start();
        try {
            Path dir = Files.createTempDirectory(baseDir, name);
            return url(dir.getFileName() + "/" + name + ".jdt");
        } catch (IOException e) {
            throw new UncheckedIOException(e);
        }
    }

    static synchronized String url(String database) {
        start();
        return "jdbc:jadeite:tcp://127.0.0.1:" + server.port() + "/" + database;
    }

    private static void start() {
        if (server != null) {
            return;
        }
        try {
            baseDir = Files.createDirectories(Path.of("target", "databases", "tcp"));
            server = new JadeiteServer(0, baseDir);
            server.start();
        } catch (IOException | SQLException e) {
            throw new IllegalStateException("cannot start the test TCP server", e);
        }
        // Bez shutdown hooka: hook Springa zamyka konteksty create-drop, których Hibernate potrzebuje
        // żywego serwera do opóźnionego DROP. Serwer ginie z halt JVM; pliki testowe są w target/.
    }
}