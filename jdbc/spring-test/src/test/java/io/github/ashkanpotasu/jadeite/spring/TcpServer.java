package io.github.ashkanpotasu.jadeite.spring;

import io.github.ashkanpotasu.jadeite.JadeiteServer;
import java.io.IOException;
import java.io.UncheckedIOException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.SQLException;
import java.sql.Statement;
import org.springframework.test.context.DynamicPropertyRegistry;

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

    /** Aplikacja loguje się zwykłą rolą, która może tylko tworzyć obiekty w {@code public}; bazę i rolę zakłada administrator. */
    static void asRole(DynamicPropertyRegistry registry, String url) {
        try (Connection c = DriverManager.getConnection(url); Statement s = c.createStatement()) {
            s.execute("CREATE ROLE library LOGIN PASSWORD 'books'");
            s.execute("GRANT CREATE ON SCHEMA public TO library");
        } catch (SQLException e) {
            throw new IllegalStateException("cannot prepare the role", e);
        }
        registry.add("spring.datasource.url", () -> url);
        registry.add("spring.datasource.username", () -> "library");
        registry.add("spring.datasource.password", () -> "books");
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