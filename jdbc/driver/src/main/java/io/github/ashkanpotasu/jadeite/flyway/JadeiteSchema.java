package io.github.ashkanpotasu.jadeite.flyway;

import java.sql.ResultSet;
import java.sql.SQLException;
import java.util.ArrayList;
import java.util.List;
import java.util.stream.Collectors;
import org.flywaydb.core.internal.database.base.Schema;
import org.flywaydb.core.internal.database.base.Table;
import org.flywaydb.core.internal.jdbc.JdbcTemplate;

/** Schemat Jadeite we Flyway (wieloschematowy, domyślnie {@code public}). */
final class JadeiteSchema extends Schema<JadeiteDatabase, JadeiteTable> {
    JadeiteSchema(JdbcTemplate jdbcTemplate, JadeiteDatabase database, String name) {
        super(jdbcTemplate, database, name);
    }

    @Override
    protected boolean doExists() throws SQLException {
        return jdbcTemplate.queryForInt("SELECT count(*) FROM information_schema.schemata WHERE schema_name = ?", name) > 0;
    }

    @Override
    protected boolean doEmpty() throws SQLException {
        return jdbcTemplate.queryForInt("SELECT count(*) FROM information_schema.tables WHERE table_schema = ?", name) == 0
                && jdbcTemplate.queryForInt("SELECT count(*) FROM information_schema.sequences WHERE sequence_schema = ?", name) == 0
                && materializedViews().isEmpty()
                && routines().isEmpty()
                && domains().isEmpty()
                && enumsAndRanges().isEmpty();
    }

    /** Domeny użytkownika w schemacie. */
    private List<String> domains() throws SQLException {
        return jdbcTemplate.queryForStringList(
                "SELECT domain_name FROM information_schema.domains WHERE domain_schema = ? ORDER BY domain_name", name);
    }

    /** Typy {@code ENUM} i zakresy schematu (udostępniane przez {@code getUDTs} w zakresie katalogowym); wielozakres znika ze swoim zakresem. */
    private List<String> enumsAndRanges() throws SQLException {
        List<String> out = new ArrayList<>();
        try (ResultSet rs = jdbcTemplate.getConnection().getMetaData().getUDTs(null, name, null, new int[] {java.sql.Types.OTHER})) {
            while (rs.next()) {
                out.add(rs.getString("TYPE_NAME"));
            }
        }
        return out;
    }

    /** Widoki zmaterializowane schematu: jak w PostgreSQL nie ma ich w {@code information_schema}, widać je w metadanych JDBC. */
    private List<String> materializedViews() throws SQLException {
        List<String> out = new ArrayList<>();
        try (ResultSet rs = jdbcTemplate.getConnection().getMetaData().getTables(null, name, null, new String[] {"MATERIALIZED VIEW"})) {
            while (rs.next()) {
                out.add(rs.getString("TABLE_NAME"));
            }
        }
        return out;
    }

    /** Funkcje, procedury i agregaty jako gotowe do {@code DROP FUNCTION}/{@code PROCEDURE}/{@code AGGREGATE} nazwy z typami argumentów. */
    private List<String[]> routines() throws SQLException {
        List<String[]> out = new ArrayList<>();
        for (var row : jdbcTemplate.queryForList("SELECT CASE prokind WHEN 'p' THEN 'PROCEDURE' WHEN 'a' THEN 'AGGREGATE' ELSE 'FUNCTION' END AS kind, proname AS name,"
                + " array_to_string(ARRAY(SELECT format_type(t, NULL) FROM unnest(proargtypes) t), ', ') AS args"
                + " FROM pg_catalog.pg_proc p JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace WHERE nspname = ?", name)) {
            String sig = database.quote(name, row.get("name")) + "(" + row.get("args") + ")";
            String kind = row.get("kind");
            out.add(new String[]{kind, "AGGREGATE".equals(kind) && sig.endsWith("()") ? sig.substring(0, sig.length() - 1) + "*)" : sig});
        }
        return out;
    }

    /** Operatory użytkownika jako gotowe do {@code DROP OPERATOR} nazwy z typami argumentów; znak zapytania pisze się w JDBC podwójnie. */
    private List<String> operators() throws SQLException {
        List<String> out = new ArrayList<>();
        for (var row : jdbcTemplate.queryForList("SELECT oprname AS name, CASE oprleft WHEN 0 THEN 'NONE' ELSE format_type(oprleft, NULL) END"
                + " || ', ' || format_type(oprright, NULL) AS args"
                + " FROM pg_catalog.pg_operator o JOIN pg_catalog.pg_namespace n ON n.oid = o.oprnamespace WHERE nspname = ?", name)) {
            out.add(database.quote(name) + "." + row.get("name").replace("?", "??") + " (" + row.get("args") + ")");
        }
        return out;
    }

    @Override
    protected void doCreate() throws SQLException {
        jdbcTemplate.execute("CREATE SCHEMA IF NOT EXISTS " + database.quote(name));
    }

    @Override
    protected void doDrop() throws SQLException {
        jdbcTemplate.execute("DROP SCHEMA " + database.quote(name) + " CASCADE");
    }

    /** Usuwa widoki zmaterializowane, widoki, tabele (najpierw te, które wskazują na inne kluczem obcym), sekwencje i funkcje. */
    @Override
    protected void doClean() throws SQLException {
        // CASCADE usuwa też widoki zbudowane na usuwanym, więc dalsze mogą już nie istnieć
        for (String v : materializedViews()) {
            jdbcTemplate.execute("DROP MATERIALIZED VIEW IF EXISTS " + database.quote(name, v) + " CASCADE");
        }
        for (String v : jdbcTemplate.queryForStringList(
                "SELECT table_name FROM information_schema.views WHERE table_schema = ? ORDER BY table_name", name)) {
            jdbcTemplate.execute("DROP VIEW IF EXISTS " + database.quote(name, v) + " CASCADE");
        }
        // przed funkcjami, bo tych z rozszerzenia nie da się usunąć osobno; vector jest wbudowany
        for (String e : jdbcTemplate.queryForStringList("SELECT extname FROM pg_catalog.pg_extension e JOIN pg_catalog.pg_namespace n"
                + " ON n.oid = e.extnamespace WHERE nspname = ? AND extname <> 'vector'", name)) {
            jdbcTemplate.execute("DROP EXTENSION IF EXISTS " + database.quote(e) + " CASCADE");
        }
        // operator wbudowanej funkcji nie zniknie razem z funkcjami
        for (String o : operators()) {
            jdbcTemplate.execute("DROP OPERATOR IF EXISTS " + o + " CASCADE");
        }
        // przed tabelami, bo funkcja może zwracać wiersz tabeli (RETURNS SETOF tabela); CASCADE usuwa też wyzwalacze
        for (String[] r : routines()) {
            jdbcTemplate.execute("DROP " + r[0] + " IF EXISTS " + r[1] + " CASCADE");
        }
        List<String> tables = jdbcTemplate.queryForStringList(
                "SELECT table_name FROM information_schema.tables WHERE table_schema = ? AND table_type = 'BASE TABLE'"
                        + " ORDER BY table_name", name);
        // jedną instrukcją: klucze obce między nimi i kolejność partycji nie mają wtedy znaczenia
        if (!tables.isEmpty()) {
            jdbcTemplate.execute(tables.stream().map(t -> database.quote(name, t)).collect(Collectors.joining(", ", "DROP TABLE ", "")));
        }
        for (String s : jdbcTemplate.queryForStringList(
                "SELECT sequence_name FROM information_schema.sequences WHERE sequence_schema = ?", name)) {
            jdbcTemplate.execute("DROP SEQUENCE " + database.quote(name, s));
        }
        // najpierw konfiguracje, bo korzystają ze słowników
        for (String[] k : new String[][] {{"CONFIGURATION", "cfg", "config"}, {"DICTIONARY", "dict", "dict"}}) {
            for (String o : jdbcTemplate.queryForStringList("SELECT " + k[1] + "name FROM pg_catalog.pg_ts_" + k[2]
                    + " JOIN pg_catalog.pg_namespace n ON n.oid = " + k[1] + "namespace WHERE nspname = ?", name)) {
                jdbcTemplate.execute("DROP TEXT SEARCH " + k[0] + " IF EXISTS " + database.quote(name, o) + " CASCADE");
            }
        }
        for (String d : domains()) {
            jdbcTemplate.execute("DROP DOMAIN IF EXISTS " + database.quote(name, d) + " CASCADE");
        }
        for (String t : enumsAndRanges()) {
            jdbcTemplate.execute("DROP TYPE IF EXISTS " + database.quote(name, t) + " CASCADE");
        }
    }

    @Override
    protected JadeiteTable[] doAllTables() throws SQLException {
        return jdbcTemplate.queryForStringList(
                        "SELECT table_name FROM information_schema.tables WHERE table_schema = ? AND table_type = 'BASE TABLE'"
                                + " ORDER BY table_name", name)
                .stream().map(t -> new JadeiteTable(jdbcTemplate, database, this, t)).toArray(JadeiteTable[]::new);
    }

    @Override
    public Table<?, ?> getTable(String table) {
        return new JadeiteTable(jdbcTemplate, database, this, table);
    }
}
