package io.github.ashkanpotasu.jadeite.jooq;

import java.math.BigDecimal;
import java.sql.DatabaseMetaData;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Types;
import java.util.ArrayList;
import java.util.HashSet;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;

import org.jooq.DSLContext;
import org.jooq.Name;
import org.jooq.Record;
import org.jooq.SQLDialect;
import org.jooq.SortOrder;
import org.jooq.TableOptions.TableType;
import org.jooq.impl.DSL;
import org.jooq.impl.QOM.GenerationOption;
import org.jooq.meta.AbstractDatabase;
import org.jooq.meta.AbstractIndexDefinition;
import org.jooq.meta.ArrayDefinition;
import org.jooq.meta.CatalogDefinition;
import org.jooq.meta.ColumnDefinition;
import org.jooq.meta.DefaultCheckConstraintDefinition;
import org.jooq.meta.DefaultDataTypeDefinition;
import org.jooq.meta.DefaultDomainDefinition;
import org.jooq.meta.DefaultEnumDefinition;
import org.jooq.meta.DefaultIndexColumnDefinition;
import org.jooq.meta.DefaultRelations;
import org.jooq.meta.DefaultSequenceDefinition;
import org.jooq.meta.DomainDefinition;
import org.jooq.meta.EnumDefinition;
import org.jooq.meta.IndexColumnDefinition;
import org.jooq.meta.IndexDefinition;
import org.jooq.meta.PackageDefinition;
import org.jooq.meta.RoutineDefinition;
import org.jooq.meta.SchemaDefinition;
import org.jooq.meta.SequenceDefinition;
import org.jooq.meta.TableDefinition;
import org.jooq.meta.UDTDefinition;
import org.jooq.meta.XMLSchemaCollectionDefinition;

/**
 * Baza dla generatora klas jOOQ (3.19 i nowsze). W konfiguracji generatora:
 * {@code <database><name>io.github.ashkanpotasu.jadeite.jooq.JadeiteDatabase</name></database>}, a w aplikacji
 * {@link SQLDialect#POSTGRES}.
 *
 * <p>Klasa jOOQ dla PostgreSQL czyta {@code pg_catalog}, którego Jadeite nie ma, więc ta bierze schemat z {@code information_schema}
 * i {@link DatabaseMetaData}. Generuje tabele, widoki (także zmaterializowane), klucze, indeksy, enumy, domeny, sekwencje, funkcje i procedury.
 */
public final class JadeiteDatabase extends AbstractDatabase {
    /** Tworzy ją jOOQ na podstawie nazwy z konfiguracji. */
    public JadeiteDatabase() {
    }

    @Override
    protected DSLContext create0() {
        return DSL.using(getConnection(), SQLDialect.POSTGRES);
    }

    DatabaseMetaData metaData() throws SQLException {
        return getConnection().getMetaData();
    }

    /** Nazwa jako wzorzec {@code LIKE}, który pasuje tylko do niej. */
    static String exactly(String name) {
        return name.replace("\\", "\\\\").replace("_", "\\_").replace("%", "\\%");
    }

    /** Wiersze zapytania dla każdego generowanego schematu, z tym schematem; {@code ?} w tekście to jego nazwa. */
    private Map<SchemaDefinition, List<Record>> perSchema(String sql) {
        Map<SchemaDefinition, List<Record>> out = new LinkedHashMap<>();
        for (String name : getInputSchemata()) {
            SchemaDefinition schema = getSchema(name);
            if (schema != null) {
                out.put(schema, create().fetch(sql, name));
            }
        }
        return out;
    }

    private Set<List<String>> untypedTypes;

    private Set<List<String>> untypedTypes() {
        if (untypedTypes == null) {
            Set<List<String>> found = new HashSet<>();
            create().fetch("""
                    SELECT n.nspname::text, t.typname::text
                    FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace
                    WHERE t.typtype IN ('r', 'm')
                       OR (t.typtype = 'b' AND n.nspname <> 'pg_catalog' AND t.typname IN ('citext', 'hstore', 'ltree', 'lquery', 'ltxtquery'))""")
                    .forEach(r -> found.add(List.of(r.get(0, String.class), r.get(1, String.class))));
            untypedTypes = found;
        }
        return untypedTypes;
    }

    String bindingFor(String schema, String udt) {
        String builtIn = CastBinding.forBuiltIn(schema, udt);
        if (builtIn != null) {
            return builtIn;
        }
        return schema != null && untypedTypes().contains(List.of(schema, udt)) ? CastBinding.Untyped.class.getCanonicalName() : null;
    }

    String untypedSchema(String udt) {
        for (List<String> pair : untypedTypes()) {
            if (pair.get(1).equals(udt)) {
                return pair.get(0);
            }
        }
        return null;
    }

    /** Typ z kolumn {@code information_schema}: {@code data_type}, {@code udt_schema}, {@code udt_name} (z domeną, gdy jest). */
    DefaultDataTypeDefinition type(Record r, Boolean nullable, String defaultValue) {
        String type = r.get("data_type", String.class);
        String udtSchema = r.get("udt_schema", String.class);
        String udt = r.get("udt_name", String.class);
        boolean array = "ARRAY".equals(type);
        if (array) {
            udt = udt.substring(1); // tablica nazywa się `_element`
            type = udt + " ARRAY";
        }
        String domain = get(r, "domain_name", String.class);
        Name user = domain == null ? DSL.name(udtSchema, udt) : DSL.name(get(r, "domain_schema", String.class), domain);
        String binding = !array && domain == null ? bindingFor(udtSchema, udt) : null;
        Integer precision = get(r, "numeric_precision", Integer.class);
        Integer moment = get(r, "datetime_precision", Integer.class);
        return new DefaultDataTypeDefinition(this, getSchema(user.first()), type, get(r, "character_maximum_length", Integer.class),
                moment != null ? moment : precision, get(r, "numeric_scale", Integer.class), nullable, defaultValue, user,
                null, binding, binding == null ? null : String.class.getName());
    }

    private static <T> T get(Record r, String field, Class<T> as) {
        return r.field(field) == null ? null : r.get(field, as);
    }

    // ---- schematy i tabele ----

    @Override
    protected List<CatalogDefinition> getCatalogs0() {
        return new ArrayList<>(List.of(new CatalogDefinition(this, "", ""))); // jOOQ sortuje oddane listy w miejscu
    }

    @Override
    protected List<SchemaDefinition> getSchemata0() {
        List<SchemaDefinition> out = new ArrayList<>();
        create().fetch("SELECT schema_name FROM information_schema.schemata ORDER BY 1")
                .forEach(r -> out.add(new SchemaDefinition(this, r.get(0, String.class), "")));
        return out;
    }

    @Override
    protected List<TableDefinition> getTables0() throws SQLException {
        List<TableDefinition> out = new ArrayList<>();
        for (Map.Entry<SchemaDefinition, List<Record>> e : perSchema(
                "SELECT table_name, view_definition FROM information_schema.views WHERE table_schema = ?").entrySet()) {
            SchemaDefinition schema = e.getKey();
            Map<String, String> views = new LinkedHashMap<>();
            e.getValue().forEach(r -> views.put(r.get(0, String.class), r.get(1, String.class)));
            try (ResultSet rs = metaData().getTables(null, exactly(schema.getInputName()), "%", null)) {
                while (rs.next()) {
                    String name = rs.getString("TABLE_NAME");
                    TableType type = switch (rs.getString("TABLE_TYPE")) {
                        case "TABLE" -> TableType.TABLE;
                        case "VIEW" -> TableType.VIEW;
                        case "MATERIALIZED VIEW" -> TableType.MATERIALIZED_VIEW;
                        default -> null; // tabele systemowe i tymczasowe
                    };
                    if (type != null) {
                        String query = views.get(name);
                        String source = query == null ? null : "create view \"" + name.replace("\"", "\"\"") + "\" as " + query;
                        out.add(new JadeiteTable(schema, name, rs.getString("REMARKS"), type, source));
                    }
                }
            }
        }
        if (tableFunctions("AsTables", true)) {
            for (Map.Entry<SchemaDefinition, List<Record>> e : perSchema(ROUTINES).entrySet()) {
                for (Record r : e.getValue()) {
                    if (r.get("returns_rows", boolean.class)) {
                        out.add(new JadeiteTableFunction(e.getKey(), r));
                    }
                }
            }
        }
        return out;
    }

    /** Czy generować funkcje z kilkoma kolumnami jako tabele albo jako funkcje. Od jOOQ 3.21 to dwa ustawienia, wcześniej jedno: albo tak, albo tak. */
    @SuppressWarnings("deprecation")
    private boolean tableFunctions(String as, boolean older) {
        try {
            return (Boolean) AbstractDatabase.class.getMethod("tableValuedFunctions" + as).invoke(this);
        } catch (ReflectiveOperationException e) {
            return tableValuedFunctions() == older;
        }
    }

    // ---- klucze, ograniczenia i indeksy ----

    private void loadKeys(String type, KeyColumn add) {
        String sql = """
                SELECT c.table_name, c.constraint_name, k.column_name
                FROM information_schema.table_constraints c JOIN information_schema.key_column_usage k
                  ON k.table_schema = c.table_schema AND k.table_name = c.table_name AND k.constraint_name = c.constraint_name
                WHERE c.table_schema = ? AND c.constraint_type = '%s' ORDER BY 1, 2, k.ordinal_position""".formatted(type);
        perSchema(sql).forEach((schema, rows) -> rows.forEach(r -> {
            TableDefinition table = getTable(schema, r.get(0, String.class));
            if (table != null) {
                add.accept(r.get(1, String.class), table, table.getColumn(r.get(2, String.class)));
            }
        }));
    }

    private interface KeyColumn {
        void accept(String key, TableDefinition table, ColumnDefinition column);
    }

    @Override
    protected void loadPrimaryKeys(DefaultRelations r) {
        loadKeys("PRIMARY KEY", r::addPrimaryKey);
    }

    @Override
    protected void loadUniqueKeys(DefaultRelations r) {
        loadKeys("UNIQUE", r::addUniqueKey);
    }

    @Override
    protected void loadForeignKeys(DefaultRelations r) throws SQLException {
        for (TableDefinition table : getTables()) {
            if (!(table instanceof JadeiteTable)) {
                continue;
            }
            try (ResultSet rs = metaData().getImportedKeys(null, table.getSchema().getInputName(), table.getInputName())) {
                while (rs.next()) {
                    SchemaDefinition schema = getSchema(rs.getString("PKTABLE_SCHEM"));
                    TableDefinition target = schema == null ? null : getTable(schema, rs.getString("PKTABLE_NAME"));
                    if (target != null) {
                        r.addForeignKey(rs.getString("FK_NAME"), table, table.getColumn(rs.getString("FKCOLUMN_NAME")), rs.getString("PK_NAME"),
                                target, target.getColumn(rs.getString("PKCOLUMN_NAME")), true);
                    }
                }
            }
        }
    }

    @Override
    protected void loadCheckConstraints(DefaultRelations r) {
        // Nazwa CHECK może się powtórzyć w innej tabeli, a `check_constraints` nie mówi, której dotyczy. Oba widoki podają jednak ograniczenia
        // tabel w tej samej kolejności (warunki domen są na końcu), więc n-ty CHECK o tej nazwie to n-ty warunek (`system.rs`).
        String sql = """
                SELECT t.table_name, t.constraint_name, c.check_clause
                FROM (SELECT *, row_number() OVER (PARTITION BY constraint_schema, constraint_name) AS n
                      FROM information_schema.table_constraints WHERE constraint_type = 'CHECK') t
                JOIN (SELECT *, row_number() OVER (PARTITION BY constraint_schema, constraint_name) AS n FROM information_schema.check_constraints) c
                  ON c.constraint_schema = t.constraint_schema AND c.constraint_name = t.constraint_name AND c.n = t.n
                WHERE t.table_schema = ? ORDER BY 1, 2""";
        perSchema(sql).forEach((schema, rows) -> rows.forEach(c -> {
            TableDefinition table = getTable(schema, c.get(0, String.class));
            if (table != null) {
                r.addCheckConstraint(table, new DefaultCheckConstraintDefinition(schema, table, c.get(1, String.class), c.get(2, String.class)));
            }
        }));
    }

    /** Część indeksu; kolejność i nazwa kolumny jak w {@link DatabaseMetaData#getIndexInfo}. */
    private record IndexPart(ColumnDefinition column, SortOrder order) {}

    @Override
    protected List<IndexDefinition> getIndexes0() throws SQLException {
        List<IndexDefinition> out = new ArrayList<>();
        Map<SchemaDefinition, List<Record>> constraints = perSchema(
                "SELECT table_name, constraint_name FROM information_schema.table_constraints WHERE table_schema = ? AND constraint_type IN ('PRIMARY KEY', 'UNIQUE')");
        for (Map.Entry<SchemaDefinition, List<Record>> e : constraints.entrySet()) {
            Set<List<String>> skipped = new HashSet<>();
            if (!getIncludeSystemIndexes()) {
                e.getValue().forEach(r -> skipped.add(List.of(r.get(0, String.class), r.get(1, String.class))));
            }
            for (TableDefinition table : getTables(e.getKey())) {
                if (table instanceof JadeiteTable) {
                    indexes(table, skipped, out);
                }
            }
        }
        return out;
    }

    private void indexes(TableDefinition table, Set<List<String>> skipped, List<IndexDefinition> out) throws SQLException {
        Map<String, List<IndexPart>> parts = new LinkedHashMap<>();
        Set<String> unique = new HashSet<>();
        try (ResultSet rs = metaData().getIndexInfo(null, table.getSchema().getInputName(), table.getInputName(), false, false)) {
            while (rs.next()) {
                String name = rs.getString("INDEX_NAME");
                // część, która jest wyrażeniem, ma tu jego tekst, więc nie znajdzie się taka kolumna
                parts.computeIfAbsent(name, n -> new ArrayList<>()).add(new IndexPart(table.getColumn(rs.getString("COLUMN_NAME")),
                        "D".equals(rs.getString("ASC_OR_DESC")) ? SortOrder.DESC : SortOrder.ASC));
                if (!rs.getBoolean("NON_UNIQUE")) {
                    unique.add(name);
                }
            }
        }
        parts.forEach((name, columns) -> {
            // jOOQ nie zna indeksów na wyrażeniach
            if (!skipped.contains(List.of(table.getInputName(), name)) && columns.stream().allMatch(p -> p.column() != null)) {
                out.add(new JadeiteIndex(table, name, unique.contains(name), columns));
            }
        });
    }

    private static final class JadeiteIndex extends AbstractIndexDefinition {
        private final List<IndexColumnDefinition> columns = new ArrayList<>();

        JadeiteIndex(TableDefinition table, String name, boolean unique, List<IndexPart> parts) {
            super(table.getSchema(), name, table, unique);
            for (IndexPart p : parts) {
                columns.add(new DefaultIndexColumnDefinition(this, p.column(), p.order(), columns.size() + 1));
            }
        }

        @Override
        protected List<IndexColumnDefinition> getIndexColumns0() {
            return columns;
        }
    }

    // ---- typy i sekwencje ----

    @Override
    protected List<EnumDefinition> getEnums0() throws SQLException {
        List<EnumDefinition> out = new ArrayList<>();
        for (String name : getInputSchemata()) {
            SchemaDefinition schema = getSchema(name);
            if (schema == null) {
                continue;
            }
            // `getUDTs` podaje jako OTHER także zakresy
            for (var row : create().fetch("""
                    SELECT t.typname::text, obj_description(t.oid, 'pg_type') FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace
                    WHERE t.typtype = 'e' AND n.nspname = ? ORDER BY 1""", name)) {
                String type = row.get(0, String.class);
                DefaultEnumDefinition e = new DefaultEnumDefinition(schema, type, row.get(1, String.class));
                create().fetch("SELECT unnest(enum_range(NULL::{0}))::text", DSL.name(name, type)).forEach(r -> e.addLiteral(r.get(0, String.class)));
                if (!e.getLiterals().isEmpty()) { // enum bez wartości nie byłby poprawną klasą
                    out.add(e);
                }
            }
        }
        return out;
    }

    @Override
    protected List<DomainDefinition> getDomains0() {
        List<DomainDefinition> out = new ArrayList<>();
        // `domain_name` bez zmiany nazwy wskazywałaby domenę samą na siebie
        perSchema("""
                SELECT domain_name AS name, domain_default, data_type, udt_schema, udt_name, character_maximum_length, numeric_precision, numeric_scale, datetime_precision
                FROM information_schema.domains WHERE domain_schema = ? ORDER BY 1""").forEach((schema, rows) -> rows.forEach(r -> {
            DefaultDomainDefinition d = new DefaultDomainDefinition(schema, r.get("name", String.class), type(r, null, r.get("domain_default", String.class)));
            create().fetch("""
                    SELECT c.check_clause FROM information_schema.domain_constraints d JOIN information_schema.check_constraints c
                      ON c.constraint_schema = d.constraint_schema AND c.constraint_name = d.constraint_name
                    WHERE d.domain_schema = ? AND d.domain_name = ? ORDER BY c.constraint_name""", schema.getInputName(), d.getInputName())
                    .forEach(c -> d.addCheckClause(c.get(0, String.class)));
            out.add(d);
        }));
        return out;
    }

    @Override
    protected List<SequenceDefinition> getSequences0() {
        List<SequenceDefinition> out = new ArrayList<>();
        perSchema("""
                SELECT sequence_name, data_type, start_value::numeric AS s, increment::numeric AS i, minimum_value::numeric AS l, maximum_value::numeric AS h, cycle_option = 'YES' AS c
                FROM information_schema.sequences WHERE sequence_schema = ? ORDER BY 1""").forEach((schema, rows) -> rows.forEach(r -> {
            String type = r.get("data_type", String.class);
            BigDecimal max = BigDecimal.valueOf(type.equals("smallint") ? Short.MAX_VALUE : type.equals("integer") ? Integer.MAX_VALUE : Long.MAX_VALUE);
            // tylko ustawienia inne niż domyślne
            out.add(new DefaultSequenceDefinition(schema, r.get("sequence_name", String.class), new DefaultDataTypeDefinition(this, schema, type), null,
                    unless(r, "s", BigDecimal.ONE), unless(r, "i", BigDecimal.ONE), unless(r, "l", BigDecimal.ONE), unless(r, "h", max),
                    r.get("c", boolean.class), null));
        }));
        return out;
    }

    private static BigDecimal unless(Record r, String field, BigDecimal usual) {
        BigDecimal v = r.get(field, BigDecimal.class);
        return v == null || v.compareTo(usual) == 0 ? null : v;
    }

    // ---- funkcje i procedury ----

    /** Funkcje, procedury i agregaty (bez rodzaju) bez funkcji wyzwalaczy; {@code returns_rows}: wynik ma kilka kolumn, więc w jOOQ jest tabelą. Kolumny za {@code overload} czyta klasa bazowa {@link JadeiteRoutine}. */
    private static final String ROUTINES = """
            SELECT specific_schema, specific_name, routine_schema, routine_name, routine_type, data_type, type_udt_schema, type_udt_name, row_type, r.type_udt_schema AS udt_schema, r.type_udt_name AS udt_name,
              routine_type IS NOT DISTINCT FROM 'FUNCTION' AND (row_type OR data_type = 'record') AS returns_rows,
              CASE WHEN count(*) OVER (PARTITION BY routine_name) > 1 THEN row_number() OVER (PARTITION BY routine_name ORDER BY specific_name) END AS overload,
              routine_type IS NULL AS is_agg, NULL::integer AS character_maximum_length, NULL::integer AS numeric_precision, NULL::integer AS numeric_scale
            FROM (SELECT x.*, data_type = 'USER-DEFINED' AND EXISTS (SELECT 1 FROM information_schema.tables t
                WHERE t.table_schema = x.type_udt_schema AND t.table_name = x.type_udt_name) AS row_type FROM information_schema.routines x) r
            WHERE routine_schema = ? AND data_type IS DISTINCT FROM 'trigger' ORDER BY routine_name, specific_name""";

    @Override
    protected List<RoutineDefinition> getRoutines0() {
        List<RoutineDefinition> out = new ArrayList<>();
        perSchema(ROUTINES).forEach((schema, rows) -> rows.forEach(r -> {
            if (tableFunctions("AsRoutines", false) || !r.get("returns_rows", boolean.class)) {
                out.add(new JadeiteRoutine(this, r));
            }
        }));
        return out;
    }

    // ---- czego Jadeite nie ma ----

    @Override
    protected List<PackageDefinition> getPackages0() {
        return new ArrayList<>();
    }

    @Override
    protected List<XMLSchemaCollectionDefinition> getXMLSchemaCollections0() {
        return new ArrayList<>();
    }

    @Override
    protected List<UDTDefinition> getUDTs0() {
        return new ArrayList<>();
    }

    @Override
    protected List<ArrayDefinition> getArrays0() {
        return new ArrayList<>();
    }

    static DefaultDataTypeDefinition stored(DefaultDataTypeDefinition type, String expression) {
        return expression == null ? type : type.generatedAlwaysAs(expression).generationOption(GenerationOption.STORED);
    }
}
