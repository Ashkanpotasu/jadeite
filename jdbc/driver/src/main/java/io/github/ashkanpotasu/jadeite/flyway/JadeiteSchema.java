package io.github.ashkanpotasu.jadeite.flyway;

import java.sql.ResultSet;
import java.sql.SQLException;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.HashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import org.flywaydb.core.api.FlywayException;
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
                && enums().isEmpty();
    }

    /** Domeny użytkownika w schemacie. */
    private List<String> domains() throws SQLException {
        return jdbcTemplate.queryForStringList(
                "SELECT domain_name FROM information_schema.domains WHERE domain_schema = ? ORDER BY domain_name", name);
    }

    /** Typy {@code ENUM} schematu (udostępniane przez {@code getUDTs} w zakresie katalogowym). */
    private List<String> enums() throws SQLException {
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
        for (var row : jdbcTemplate.queryForList("SELECT routine_type AS kind, routine_name AS name, specific_name AS signature"
                + " FROM information_schema.routines WHERE routine_schema = ?", name)) {
            String sig = database.quote(name, row.get("name")) + row.get("signature").substring(row.get("name").length());
            String kind = row.get("kind") == null ? "AGGREGATE" : row.get("kind"); // jak w PostgreSQL: agregat jest na liście bez rodzaju
            out.add(new String[]{kind, "AGGREGATE".equals(kind) && sig.endsWith("()") ? sig.substring(0, sig.length() - 1) + "*)" : sig});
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
        // przed tabelami, bo funkcja może zwracać wiersz tabeli (RETURNS SETOF tabela); CASCADE usuwa też wyzwalacze
        for (String[] r : routines()) {
            jdbcTemplate.execute("DROP " + r[0] + " IF EXISTS " + r[1] + " CASCADE");
        }
        List<String> tables = jdbcTemplate.queryForStringList(
                "SELECT table_name FROM information_schema.tables WHERE table_schema = ? AND table_type = 'BASE TABLE'"
                        + " ORDER BY table_name", name);
        Map<String, Set<String>> referencedBy = new HashMap<>();
        for (var row : jdbcTemplate.queryForList("SELECT fk.table_name AS child, pk.table_name AS parent"
                + " FROM information_schema.referential_constraints rc"
                + " JOIN information_schema.key_column_usage fk ON fk.constraint_name = rc.constraint_name"
                + "  AND fk.constraint_schema = rc.constraint_schema"
                + " JOIN information_schema.key_column_usage pk ON pk.constraint_name = rc.unique_constraint_name"
                + "  AND pk.constraint_schema = rc.unique_constraint_schema"
                + " WHERE rc.constraint_schema = ? AND fk.table_schema = ? AND pk.table_schema = ?", name, name, name)) {
            if (!row.get("child").equals(row.get("parent"))) {
                referencedBy.computeIfAbsent(row.get("parent"), k -> new HashSet<>()).add(row.get("child"));
            }
        }
        List<String> order = new ArrayList<>();
        Set<String> done = new HashSet<>();
        while (order.size() < tables.size()) {
            int before = order.size();
            for (String t : tables) {
                if (!done.contains(t) && done.containsAll(referencedBy.getOrDefault(t, Set.of()))) {
                    order.add(t);
                    done.add(t);
                }
            }
            if (order.size() == before) {
                throw new FlywayException("Cannot clean schema \"" + name + "\": foreign keys form a cycle");
            }
        }
        for (String t : order) {
            jdbcTemplate.execute("DROP TABLE " + database.quote(name, t));
        }
        for (String s : jdbcTemplate.queryForStringList(
                "SELECT sequence_name FROM information_schema.sequences WHERE sequence_schema = ?", name)) {
            jdbcTemplate.execute("DROP SEQUENCE " + database.quote(name, s));
        }
        for (String d : domains()) {
            jdbcTemplate.execute("DROP DOMAIN IF EXISTS " + database.quote(name, d) + " CASCADE");
        }
        for (String t : enums()) {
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
