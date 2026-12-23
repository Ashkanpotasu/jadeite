package io.github.ashkanpotasu.jadeite;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.StringWriter;
import java.nio.file.Files;
import java.nio.file.Path;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Statement;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import liquibase.Scope;
import liquibase.command.CommandScope;
import liquibase.database.Database;
import liquibase.database.DatabaseFactory;
import liquibase.database.jvm.JdbcConnection;
import liquibase.resource.ClassLoaderResourceAccessor;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;

/** Obsługa Jadeite w Liquibase (wtyczka z tego JAR-a, znajdowana przez ServiceLoader). */
class LiquibaseTest {
    private static final String CHANGELOG = "liquibase/changelog.xml";

    /** Czy to wczesne Liquibase 4 (bez pamięci „nic do zrobienia”, polecenia łączą się same)? */
    private static final boolean FOUR_NINE = LiquibaseTest.class.getClassLoader()
            .getResource("liquibase/changelog/FastCheckService.class") == null;

    @TempDir
    Path dir;

    /** Polecenie Liquibase na nowym połączeniu (jak narzędzie z linii poleceń albo Spring – każde osobno). */
    private static String run(String url, String command, Map<String, Object> args) throws Exception {
        return runFile(url, CHANGELOG, null, command, args);
    }

    private static String runFile(String url, String changelog, String defaultSchema, String command, Map<String, Object> args) throws Exception {
        StringWriter out = new StringWriter();
        try (Connection c = DriverManager.getConnection(url)) {
            if (defaultSchema != null) {
                c.setSchema(defaultSchema);
            }
            Database db = DatabaseFactory.getInstance().findCorrectDatabaseImplementation(new JdbcConnection(c));
            assertEquals("jadeite", db.getShortName(), db.getClass().getName());
            if (defaultSchema != null) {
                db.setDefaultSchemaName(defaultSchema);
                db.setLiquibaseSchemaName(defaultSchema);
            }
            // Liquibase 4 pamięta w procesie „nic do zrobienia” i nie zapomina tego po rollback (przy każdej bazie)
            forgetNothingToDo();
            Scope.child(Scope.Attr.resourceAccessor.name(), new ClassLoaderResourceAccessor(), () -> {
                // Liquibase 4.9 (-Dboot2) łączy się sam i zna tylko adres
                CommandScope scope = new CommandScope(command).addArgumentValue(FOUR_NINE ? "url" : "database", FOUR_NINE ? url : db)
                        .addArgumentValue("changelogFile", changelog).setOutput(new java.io.OutputStream() {
                            @Override
                            public void write(int b) {
                                out.write(b);
                            }
                        });
                if (FOUR_NINE && defaultSchema != null) {
                    scope.addArgumentValue("defaultSchemaName", defaultSchema);
                }
                args.forEach(scope::addArgumentValue);
                scope.execute();
            });
        }
        return out.toString();
    }

    /** Przez nazwę: tej klasy nie ma jeszcze w Liquibase 4.9. */
    private static void forgetNothingToDo() throws ReflectiveOperationException {
        if (!FOUR_NINE) {
            Class<?> type = Class.forName("liquibase.changelog.FastCheckService");
            type.getMethod("clearCache").invoke(Scope.getCurrentScope().getSingleton(type.asSubclass(liquibase.SingletonObject.class)));
        }
    }

    private static List<String> column(String url, String sql) throws SQLException {
        List<String> values = new ArrayList<>();
        try (Connection c = DriverManager.getConnection(url); Statement s = c.createStatement(); ResultSet rs = s.executeQuery(sql)) {
            while (rs.next()) {
                values.add(rs.getString(1));
            }
        }
        return values;
    }

    /** SQLState błędu zapytania (null = bez błędu). */
    private static String sqlState(String url, String sql) throws SQLException {
        try (Connection c = DriverManager.getConnection(url); Statement s = c.createStatement()) {
            s.executeQuery(sql).close();
            return null;
        } catch (SQLException e) {
            return e.getSQLState();
        }
    }

    private static List<String> tables(String url) throws SQLException {
        return column(url, "SELECT table_name FROM information_schema.tables WHERE table_schema = 'public' ORDER BY 1");
    }

    private static List<String> columns(String url, String table) throws SQLException {
        return column(url, "SELECT column_name || ' ' || data_type || coalesce('(' || character_maximum_length || ')', '')"
                + " || ' ' || is_nullable || coalesce(' ' || column_default, '') FROM information_schema.columns"
                + " WHERE table_name = '" + table + "' ORDER BY ordinal_position");
    }

    /** Indeksy tabeli z {@code getIndexInfo}: nazwa i kolumna, po kolei. */
    private static List<String> indexes(String url, String table) throws SQLException {
        List<String> out = new ArrayList<>();
        try (Connection c = DriverManager.getConnection(url);
             ResultSet rs = c.getMetaData().getIndexInfo(null, "public", table, false, true)) {
            while (rs.next()) {
                out.add(rs.getString("INDEX_NAME") + " " + rs.getString("COLUMN_NAME"));
            }
        }
        out.sort(null);
        return out;
    }

    @Test
    void typicalChangesApplyRollBackAndDropAll() throws Exception {
        String url = "jdbc:jadeite:" + dir.resolve("lb.jdt");

        // updateSql na pustej bazie (Liquibase sprawdza nieistniejące tabele i robi commit po błędzie)
        String sql = run(url, "updateSql", Map.of());
        assertTrue(sql.contains("CREATE INDEX address_city_idx ON public.address(city)"), sql);
        assertTrue(sql.contains("photo BYTEA") && sql.contains("uid UUID"), sql);
        assertTrue(sql.contains("ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED"), sql);
        assertTrue(sql.contains("address_person_city_uk UNIQUE (person_id, city) DEFERRABLE"), sql);

        run(url, "update", Map.of());
        assertEquals(List.of("address", "city_list", "databasechangelog", "databasechangeloglock", "person"), tables(url));
        assertEquals(List.of(
                "id bigint NO",
                "full_name character varying(300) NO",
                "email character varying(200) YES",
                "created timestamp without time zone YES now()",
                "active boolean YES",
                "score numeric YES 0",
                "photo bytea YES",
                "bio text YES",
                "uid uuid YES",
                "born date YES",
                "wake time without time zone YES",
                "ratio double precision YES",
                "small smallint YES",
                "flag character(1) YES",
                "money numeric YES",
                "title character varying(50) YES",
                "age integer YES"), columns(url, "person"));
        assertEquals(List.of("Ala 30 12.50 1990-05-01 2f1a9d2e-3c55-4c6e-9b8a-1f0d4c3b2a10"),
                column(url, "SELECT full_name || ' ' || age || ' ' || score || ' ' || born || ' ' || uid FROM person"));
        assertEquals(List.of("Kraków"), column(url, "SELECT city FROM address"));
        assertEquals(List.of("Kraków"), column(url, "SELECT city FROM city_list"));
        assertEquals(List.of("Kraków 1"), column(url, "SELECT city || ' ' || n FROM city_count"));
        assertEquals(List.of(), column(url, "SELECT sequence_name FROM information_schema.sequences"));

        // drugi raz nic nie robi, a sumy kontrolne się zgadzają
        run(url, "update", Map.of());
        run(url, "validate", Map.of());
        assertEquals(List.of("6"), column(url, "SELECT count(*) FROM databasechangelog"));

        // cofnięcie do tagu: wraca wszystko, co usunął zestaw 6
        run(url, "rollback", Map.of("tag", "before-drops"));
        assertEquals(List.of("address", "checked", "city_list", "databasechangelog", "databasechangeloglock", "person"), tables(url));
        assertTrue(columns(url, "person").contains("nick character varying(30) YES"), columns(url, "person").toString());
        assertEquals(List.of("100", "105"), column(url, "SELECT nextval('ticket_seq') FROM generate_series(1, 2)"));
        assertEquals(List.of("address_city_idx city", "address_person_city_uk city", "address_person_city_uk person_id",
                "address_pk id"), indexes(url, "address"));
        // opis istniejącego schematu (numeracja IDENTITY, sekwencje, indeksy, widoki)
        Path described = dir.resolve("described.xml");
        run(url, "generateChangelog", Map.of("changelogFile", described.toString()));
        String xml = Files.readString(described);
        for (String part : List.of("autoIncrement=\"true\"", "sequenceName=\"ticket_seq\"", "indexName=\"address_city_idx\"",
                "constraintName=\"address_person_fk\"", "name=\"money\" type=\"numeric\"", "type=\"numeric(5, 2)\"", "viewName=\"city_list\"", "constraintName=\"address_person_city_uk\"",
                "remarks=\"Osoby\"", "remarks=\"Życiorys\"")) {
            assertTrue(xml.contains(part), part + " w " + xml);
        }
        // i znowu do przodu
        run(url, "update", Map.of());
        assertFalse(tables(url).contains("checked"));

        // dropAll (Spring: spring.liquibase.drop-first) czyta schemat i usuwa wszystko
        run(url, "dropAll", Map.of());
        assertEquals(List.of(), tables(url));
        // city_count znika przez CASCADE tabeli; niezależnego Liquibase nie widzi (czyta tylko typ VIEW – z PostgreSQL tak samo)
        assertEquals("42P01", sqlState(url, "SELECT * FROM city_count"));
        assertEquals(null, sqlState(url, "SELECT * FROM constant"));
        try (Connection c = DriverManager.getConnection(url); Statement s = c.createStatement()) {
            s.execute("DROP MATERIALIZED VIEW constant");
        }
        assertEquals(List.of(), column(url, "SELECT sequence_name FROM information_schema.sequences"));
        run(url, "update", Map.of());
        assertEquals(List.of("Ala"), column(url, "SELECT full_name FROM person"));
    }

    /** Niepuste komentarze z wyniku {@code DatabaseMetaData}: nazwa → {@code REMARKS}. */
    private static Map<String, String> remarks(ResultSet result, String name) throws SQLException {
        Map<String, String> out = new java.util.HashMap<>();
        try (ResultSet rs = result) {
            while (rs.next()) {
                if (rs.getString("REMARKS") != null) {
                    out.put(rs.getString(name), rs.getString("REMARKS"));
                }
            }
        }
        return out;
    }

    @Test
    void customSchemaUpdateAndDropAll() throws Exception {
        String url = "jdbc:jadeite:" + dir.resolve("lb-schema.jdt");
        try (Connection c = DriverManager.getConnection(url); Statement s = c.createStatement()) {
            s.execute("CREATE SCHEMA custom_app");
            s.execute("CREATE TABLE public.untouched (id INT PRIMARY KEY)");
            s.execute("INSERT INTO public.untouched VALUES (7)");
        }
        runFile(url, "liquibase/schemas.xml", "custom_app", "update", Map.of());
        assertEquals(List.of("alpha"), column(url, "SELECT label FROM custom_app.widget_v"));
        assertEquals(List.of("extra", "id", "label"),
                column(url, "SELECT column_name FROM information_schema.columns WHERE table_schema = 'custom_app' AND table_name = 'widget' ORDER BY 1"));
        try (Connection c = DriverManager.getConnection(url)) {
            assertEquals(Map.of("widget", "Widżety"), remarks(c.getMetaData().getTables(null, "custom_app", "widget", null), "TABLE_NAME"));
            assertEquals(Map.of("label", "Etykieta", "extra", "dodana 'później'"),
                    remarks(c.getMetaData().getColumns(null, "custom_app", "widget", null), "COLUMN_NAME"));
        }
        assertEquals(List.of("7"), column(url, "SELECT id FROM public.untouched"));
        assertEquals(List.of(), column(url, "SELECT table_name FROM information_schema.tables WHERE table_schema = 'public' AND table_name = 'widget'"));

        runFile(url, "liquibase/schemas.xml", "custom_app", "dropAll", Map.of("schemas", "custom_app"));
        assertEquals(List.of(), column(url, "SELECT table_name FROM information_schema.tables WHERE table_schema = 'custom_app'"));
        assertEquals(List.of("7"), column(url, "SELECT id FROM public.untouched"));
    }

    @Test
    void enumTypeMigration() throws Exception {
        String url = "jdbc:jadeite:" + dir.resolve("lb-enum.jdt");
        runFile(url, "liquibase/enums.xml", null, "update", Map.of());
        assertEquals(List.of("active"), column(url, "SELECT state FROM account WHERE id = 1"));
    }

    @Test
    void domainTypeMigration() throws Exception {
        String url = "jdbc:jadeite:" + dir.resolve("lb-domain.jdt");
        runFile(url, "liquibase/domains.xml", null, "update", Map.of());
        assertEquals(List.of("10"), column(url, "SELECT amount FROM invoice WHERE id = 1"));
    }

    /** Procedury i wyzwalacze: {@code createProcedure} ma treść ze średnikami, których Liquibase nie może podzielić. */
    @Test
    void proceduresAndTriggers() throws Exception {
        String url = "jdbc:jadeite:" + dir.resolve("routines.jdt");
        runFile(url, "liquibase/routines.xml", null, "update", Map.of());
        assertEquals(List.of("first"), column(url, "SELECT name FROM item"));
        assertEquals(List.of("INSERT first"), column(url, "SELECT note FROM item_log"));
        assertEquals(List.of("log_item"), column(url, "SELECT routine_name FROM information_schema.routines"));
        assertEquals(List.of(), column(url, "SELECT trigger_name FROM information_schema.triggers"));
    }
}
