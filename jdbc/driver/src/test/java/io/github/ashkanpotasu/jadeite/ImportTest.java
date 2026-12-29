package io.github.ashkanpotasu.jadeite;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.PrintStream;
import java.io.SequenceInputStream;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Savepoint;
import java.sql.Statement;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;

/** Wczytywanie plików {@code pg_dump} (0.11.0, 23g3): {@code importDump}, {@code RUNSCRIPT} i polecenie w terminalu. */
class ImportTest {
    private static final String DUMP = """
            \\restrict abc
            SET client_encoding = 'UTF8';
            SELECT pg_catalog.set_config('search_path', '', false);
            CREATE TABLE public.osoba (id integer NOT NULL, imie text);
            ALTER TABLE public.osoba OWNER TO postgres;
            COPY public.osoba (id, imie) FROM stdin;
            1\tŻaneta
            2\t\\N
            \\.
            ALTER TABLE ONLY public.osoba ADD CONSTRAINT osoba_pkey PRIMARY KEY (id);
            GRANT SELECT ON TABLE public.osoba TO czytelnik;
            \\unrestrict abc
            """;

    @TempDir
    Path dir;

    private interface Body {
        void run(JadeiteConnection c) throws Exception;
    }

    /** To samo w procesie i przez serwer. */
    private void both(Body body) throws Exception {
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:mem:")) {
            body.run(c.unwrap(JadeiteConnection.class));
        }
        JadeiteServer server = new JadeiteServer(0, dir);
        server.start();
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:tcp://127.0.0.1:" + server.port() + "/import.jdt")) {
            body.run(c.unwrap(JadeiteConnection.class));
        } finally {
            server.stop();
        }
    }

    private static InputStream text(String s) {
        return new ByteArrayInputStream(s.getBytes(StandardCharsets.UTF_8));
    }

    private static String one(Connection c, String sql) throws SQLException {
        try (Statement s = c.createStatement(); ResultSet r = s.executeQuery(sql)) {
            assertTrue(r.next());
            return r.getString(1);
        }
    }

    @Test
    void loadsAFile() throws Exception {
        Path file = Files.writeString(dir.resolve("dump.sql"), DUMP);
        both(c -> {
            ImportResult r = c.importDump(file);
            assertEquals(2, r.rows());
            assertEquals(1, r.skippedCount());
            ImportResult.Skipped s = r.skipped().get(0);
            assertEquals(new ImportResult.Skipped(11, "GRANT SELECT ON TABLE public.osoba TO czytelnik", "00000",
                    "role \"czytelnik\" does not exist in this database"), s);
            assertFalse(s.isError());
            assertEquals("OWNER TO is ignored: role \"postgres\" does not exist", c.getWarnings().getMessage());
            assertNull(c.getWarnings().getNextWarning());
            assertTrue(c.getAutoCommit());
            assertEquals("Żaneta", one(c, "SELECT imie FROM osoba WHERE id = 1")); // search_path wrócił
        });
    }

    @Test
    void anErrorUndoesEverythingAndNamesTheLine() throws Exception {
        both(c -> {
            SQLException e = assertThrows(SQLException.class, () -> c.importDump(text("CREATE TABLE a (id int);\n\nSELECT nic;"), false));
            assertEquals("42703", e.getSQLState());
            assertTrue(e.getMessage().contains("script line 3"), e.getMessage());
            assertEquals("0", one(c, "SELECT count(*) FROM information_schema.tables WHERE table_name = 'a'"));
            ImportResult r = c.importDump(text("CREATE TABLE a (id int);\n\nSELECT nic;\nINSERT INTO a VALUES (1), (2)"), true);
            assertEquals(2, r.statements());
            assertEquals(2, r.rows());
            assertTrue(r.skipped().get(0).isError());
            assertEquals("42703", r.skipped().get(0).sqlState());
            assertEquals("2", one(c, "SELECT count(*) FROM a"));
        });
    }

    @Test
    void belongsToTheCurrentTransaction() throws Exception {
        both(c -> {
            c.setAutoCommit(false);
            c.importDump(text("CREATE TABLE a (id int PRIMARY KEY); INSERT INTO a VALUES (1);"), false);
            assertEquals("1", one(c, "SELECT count(*) FROM a"));
            c.rollback();
            assertEquals("0", one(c, "SELECT count(*) FROM information_schema.tables WHERE table_name = 'a'"));
            c.importDump(text("CREATE TABLE a (id int PRIMARY KEY); INSERT INTO a VALUES (1);"), false);
            c.commit();
            // błąd: transakcja czeka na rollback, jak po każdej instrukcji
            assertThrows(SQLException.class, () -> c.importDump(text("INSERT INTO a VALUES (2); INSERT INTO a VALUES (2);"), false));
            assertEquals("25P02", assertThrows(SQLException.class, () -> one(c, "SELECT 1")).getSQLState());
            assertEquals("25P02", assertThrows(SQLException.class, () -> c.importDump(text("SELECT 1"), false)).getSQLState());
            c.rollback();
            // ...albo na powrót do savepointu
            try (Statement s = c.createStatement()) {
                s.execute("INSERT INTO a VALUES (3)");
                Savepoint p = c.setSavepoint();
                assertThrows(SQLException.class, () -> c.importDump(text("INSERT INTO a VALUES (4); INSERT INTO a VALUES (4);"), false));
                c.rollback(p);
                s.execute("INSERT INTO a VALUES (5)");
            }
            c.commit();
            assertEquals("9", one(c, "SELECT sum(id) FROM a"));
            c.commit();
            c.setReadOnly(true);
            assertEquals("25006", assertThrows(SQLException.class, () -> c.importDump(text("SELECT 1"), false)).getSQLState());
        });
    }

    /** Strumień, który się urwie w połowie, niczego nie zostawia, a połączenie działa dalej. */
    @Test
    void aBrokenStreamUndoesEverything() throws Exception {
        String half = "CREATE TABLE a (id int);\nCOPY a FROM stdin;\n" + "1\n".repeat(1_500_000);
        InputStream broken = new InputStream() {
            @Override
            public int read() throws IOException {
                throw new IOException("kabel");
            }
        };
        both(c -> {
            IOException e = assertThrows(IOException.class, () -> c.importDump(new SequenceInputStream(text(half), broken), true));
            assertEquals("kabel", e.getMessage());
            assertEquals("0", one(c, "SELECT count(*) FROM information_schema.tables WHERE table_name = 'a'"));
            ImportResult r = c.importDump(text(half + "\\.\n"), false); // kilka kawałków po 1 MiB
            assertEquals(1_500_000, r.rows());
        });
    }

    @Test
    void runscript() throws Exception {
        Path file = Files.writeString(dir.resolve("run.sql"), DUMP + "SELECT nic;\n");
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:mem:"); Statement s = c.createStatement()) {
            assertThrows(SQLException.class, () -> s.executeUpdate("RUNSCRIPT FROM '" + file + "'"));
            assertEquals(2, s.executeUpdate("RUNSCRIPT FROM '" + file + "' (CONTINUE_ON_ERROR)"));
            StringBuilder all = new StringBuilder();
            for (var w = s.getWarnings(); w != null; w = w.getNextWarning()) {
                all.append(w.getMessage()).append('\n');
            }
            assertTrue(all.toString().contains("script line 11: skipped GRANT"), all.toString());
            assertTrue(all.toString().contains("script line 13: skipped SELECT nic"), all.toString());
            c.setAutoCommit(false);
            try (PreparedStatement p = c.prepareStatement("RUNSCRIPT FROM ?")) {
                s.execute("DROP TABLE osoba");
                p.setString(1, Files.writeString(dir.resolve("ok.sql"), DUMP).toString());
                assertEquals(2, p.executeUpdate());
            }
            c.commit();
            assertEquals("2", one(c, "SELECT count(*) FROM osoba"));
            c.commit();
            c.setReadOnly(true);
            assertEquals("25006", assertThrows(SQLException.class, () -> s.execute("RUNSCRIPT FROM '" + file + "'")).getSQLState());
        }
        // serwer: tylko pliki z jego katalogu
        Path data = Files.createDirectory(dir.resolve("data"));
        Files.writeString(data.resolve("inside.sql"), DUMP);
        JadeiteServer server = new JadeiteServer(0, data);
        server.start();
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:tcp://127.0.0.1:" + server.port() + "/run.jdt");
                Statement s = c.createStatement()) {
            assertEquals(2, s.executeUpdate("RUNSCRIPT FROM 'inside.sql'"));
            for (String path : new String[] {file.toString(), "../run.sql"}) {
                assertEquals("42501", assertThrows(SQLException.class, () -> s.execute("RUNSCRIPT FROM '" + path + "'")).getSQLState());
            }
            assertEquals("42809", assertThrows(SQLException.class, () -> s.execute("RUNSCRIPT FROM 'run.jdt'")).getSQLState());
        } finally {
            server.stop();
        }
    }

    private record Output(int code, String out, String err) {}

    private static Output command(InputStream in, String... args) {
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        ByteArrayOutputStream err = new ByteArrayOutputStream();
        int code = JadeiteImport.run(args, in, new PrintStream(out, true, StandardCharsets.UTF_8), new PrintStream(err, true, StandardCharsets.UTF_8));
        return new Output(code, out.toString(StandardCharsets.UTF_8), err.toString(StandardCharsets.UTF_8));
    }

    @Test
    void terminalCommand() throws Exception {
        Path file = Files.writeString(dir.resolve("dump.sql"), DUMP);
        Path db = dir.resolve("cli.jdt");
        InputStream none = InputStream.nullInputStream();
        Output o = command(none, db.toString(), file.toString());
        assertEquals(0, o.code, o.err);
        assertTrue(o.out.contains("2 rows, 1 skipped"), o.out);
        assertTrue(o.err.contains("line 11: skipped GRANT"), o.err);
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:" + db)) {
            assertEquals("2", one(c, "SELECT count(*) FROM osoba"));
        }
        o = command(text("INSERT INTO osoba VALUES (1, 'x');"), "jdbc:jadeite:" + db, "-");
        assertEquals(1, o.code);
        assertTrue(o.err.startsWith("nothing was loaded: ") && o.err.contains("script line 1"), o.err);
        o = command(text("INSERT INTO osoba VALUES (1, 'x'); INSERT INTO osoba VALUES (3, 'x')"), "--continue-on-error", db.toString(), "-");
        assertEquals(3, o.code);
        assertTrue(o.out.contains("1 statements, 1 rows, 1 skipped"), o.out);
        for (String[] bad : new String[][] {{}, {db.toString()}, {"--other", db.toString(), file.toString()}, {db.toString(), "missing.sql"}, {"a", "b", "c"}}) {
            assertEquals(2, command(none, bad).code);
        }
        assertFalse(Files.exists(Path.of("a")));
        assertFalse(Files.exists(Path.of("--other")));
        assertNotNull(o.err);

        // case-insensitive URL prefix + 1-arg importDump(InputStream) + null-safe Skipped.isError()
        Path ci = dir.resolve("ci.jdt");
        o = command(none, "JDBC:JADEITE:" + ci, file.toString());
        assertEquals(0, o.code, o.err);
        try (JadeiteConnection c = DriverManager.getConnection("jdbc:jadeite:" + ci).unwrap(JadeiteConnection.class)) {
            ImportResult r = c.importDump(text("INSERT INTO osoba VALUES (99, 'stream');"));
            assertEquals(1, r.rows());
        }
        assertFalse(new ImportResult.Skipped(1, "GRANT", null, "ignored").isError());
    }
}
