package io.github.ashkanpotasu.jadeite;

import java.sql.Connection;
import java.sql.DatabaseMetaData;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.RowIdLifetime;
import java.sql.SQLException;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import java.util.StringJoiner;

/**
 * Opis bazy dla narzędzi (Hibernate, Flyway, IDE). Dane o tabelach, kolumnach i kluczach to zwykłe zapytania do
 * {@code information_schema}, więc pokazują to samo, co SQL. Nazwy typów jak w PostgreSQL ({@code int8},
 * {@code varchar}), kolumny wyników jak w specyfikacji JDBC. Wszystko leży w jednym schemacie {@code public};
 * katalog (baza) nazywa się {@code jadeite}, a w wynikach, jak w sterowniku PostgreSQL, ma wartość NULL.
 */
final class JadeiteDatabaseMetaData implements DatabaseMetaData {
    /** Wersja silnika (taka sama jak w {@code core/Cargo.toml}). */
    // silnik jest w JAR-ze sterownika, więc ma tę samą wersję
    static final String PRODUCT_VERSION = Version.FULL;
    static final int PRODUCT_MAJOR = Version.MAJOR, PRODUCT_MINOR = Version.MINOR;

    private final JadeiteConnection connection;

    JadeiteDatabaseMetaData(JadeiteConnection connection) {
        this.connection = connection;
    }

    // ---- typy: nazwa PostgreSQL (udt_name) → java.sql.Types i rozmiar ----

    /** Kod {@code java.sql.Types} dla kolumny z nazwą typu {@code udt} i rodzajem {@code dataType} (zgodny z {@link JadeiteResultSetMetaData}). */
    private static String jdbcType(String udt, String dataType) {
        // typ złożony (podzapytanie nie zależy od wiersza, więc jest liczone raz)
        String struct = "(" + udt.replace("udt_name", "udt_schema") + ", " + udt + ") IN (SELECT user_defined_type_schema, user_defined_type_name"
                + " FROM information_schema.user_defined_types WHERE user_defined_type_category = 'STRUCTURED')";
        return "CASE WHEN " + dataType + " = 'ARRAY' THEN 2003 WHEN " + dataType + " = 'USER-DEFINED' AND " + struct + " THEN 2002"
                + " WHEN " + udt + " = 'bool' THEN 16 WHEN " + udt + " = 'int2' THEN 5 WHEN " + udt + " = 'int4' THEN 4"
                + " WHEN " + udt + " IN ('int8', 'oid') THEN -5 WHEN " + udt + " IN ('float8', 'money') THEN 8 WHEN " + udt + " = 'float4' THEN 7"
                + " WHEN " + udt + " IN ('text', 'varchar') THEN 12 WHEN " + udt + " = 'bpchar' THEN 1"
                + " WHEN " + udt + " = 'bytea' THEN -2 WHEN " + udt + " = 'bit' THEN -7"
                + " WHEN " + udt + " = 'numeric' THEN 2 WHEN " + udt + " = 'date' THEN 91 WHEN " + udt + " = 'time' THEN 92 WHEN " + udt + " = 'timetz' THEN 2013"
                + " WHEN " + udt + " = 'timestamp' THEN 93 WHEN " + udt + " = 'timestamptz' THEN 2014"
                + " WHEN " + udt + " = 'xml' THEN 2009 WHEN " + udt + " = 'refcursor' THEN 2012 ELSE 1111 END";
    }

    private static String columnSize(String udt, String charLen, String numPrec) {
        return "CASE WHEN " + udt + " IN ('varchar', 'bpchar', 'bit', 'varbit') THEN COALESCE(" + charLen + ", 2147483647)"
                + "  WHEN " + udt + " = 'numeric' THEN COALESCE(" + numPrec + ", 0) WHEN " + udt + " = 'int2' THEN 5"
                + "  WHEN " + udt + " IN ('int4', 'oid') THEN 10 WHEN " + udt + " = 'int8' THEN 19 WHEN " + udt + " = 'float8' THEN 17"
                + "  WHEN " + udt + " = 'float4' THEN 8 WHEN " + udt + " = 'bool' THEN 1 WHEN " + udt + " = 'date' THEN 13"
                + "  WHEN " + udt + " = 'time' THEN 15 WHEN " + udt + " = 'timetz' THEN 21 WHEN " + udt + " = 'timestamp' THEN 29 WHEN " + udt + " = 'timestamptz' THEN 35"
                + "  WHEN " + udt + " = 'uuid' THEN 36 WHEN " + udt + " = 'interval' THEN 49 ELSE 2147483647 END";
    }

    private static String decimalDigits(String udt, String numScale, String dtPrec) {
        return "CASE WHEN " + udt + " = 'numeric' THEN COALESCE(" + numScale + ", 0)"
                + "  WHEN " + udt + " IN ('time', 'timetz', 'timestamp', 'timestamptz', 'interval') THEN " + dtPrec
                + "  WHEN " + udt + " = 'float8' THEN 17 WHEN " + udt + " = 'float4' THEN 8 ELSE 0 END";
    }

    private static String radix(String udt) {
        return "CASE WHEN " + udt + " IN ('int2', 'int4', 'int8', 'oid', 'float4', 'float8', 'numeric') THEN 10 END";
    }

    /**
     * Komentarze ({@code COMMENT ON}) jako tabela {@code k}. {@code information_schema.comments} widzą tylko zapytania sterownika.
     *
     * @param part nazwa kolumny albo {@code null}, gdy chodzi o cały obiekt
     */
    private static String comments(String kind, String schema, String object, String part) {
        return " LEFT JOIN information_schema.comments k ON k.object_kind = '" + kind + "' AND k.object_schema = " + schema
                + " AND k.object_name = " + object + (part == null ? "" : " AND k.part_name = " + part);
    }

    /** Część wspólna wyniku: od {@code FROM} kolumny {@code c} z {@code information_schema.columns}. */
    private static final String COLUMNS = "SELECT NULL::text AS \"TABLE_CAT\", c.table_schema AS \"TABLE_SCHEM\","
            + " c.table_name AS \"TABLE_NAME\", c.column_name AS \"COLUMN_NAME\","
            + " " + jdbcType("c.udt_name", "c.data_type") + " AS \"DATA_TYPE\", COALESCE(c.domain_name, c.udt_name) AS \"TYPE_NAME\","
            + " " + columnSize("c.udt_name", "c.character_maximum_length", "c.numeric_precision") + " AS \"COLUMN_SIZE\","
            + " NULL::integer AS \"BUFFER_LENGTH\","
            + " " + decimalDigits("c.udt_name", "c.numeric_scale", "c.datetime_precision") + " AS \"DECIMAL_DIGITS\","
            + " " + radix("c.udt_name") + " AS \"NUM_PREC_RADIX\","
            + " CASE c.is_nullable WHEN 'YES' THEN 1 ELSE 0 END AS \"NULLABLE\", k.comment AS \"REMARKS\","
            + " c.column_default AS \"COLUMN_DEF\", NULL::integer AS \"SQL_DATA_TYPE\", NULL::integer AS \"SQL_DATETIME_SUB\","
            + " c.character_octet_length AS \"CHAR_OCTET_LENGTH\", c.ordinal_position AS \"ORDINAL_POSITION\","
            + " c.is_nullable AS \"IS_NULLABLE\", NULL::text AS \"SCOPE_CATALOG\", NULL::text AS \"SCOPE_SCHEMA\","
            + " NULL::text AS \"SCOPE_TABLE\", CASE WHEN c.domain_name IS NOT NULL THEN (" + jdbcType("c.udt_name", "c.data_type") + ")::smallint END AS \"SOURCE_DATA_TYPE\","
            + " CASE WHEN c.is_identity = 'YES' OR c.column_default LIKE 'nextval(%' THEN 'YES' ELSE 'NO' END AS \"IS_AUTOINCREMENT\","
            + " CASE c.is_generated WHEN 'ALWAYS' THEN 'YES' ELSE 'NO' END AS \"IS_GENERATEDCOLUMN\""
            + " FROM information_schema.columns c" + comments("COLUMN", "c.table_schema", "c.table_name", "c.column_name") + " WHERE true";

    /** Klucze obce: {@code rc} = ograniczenie, {@code fk} = kolumny wskazujące, {@code pk} = wskazywane. */
    private static final String KEYS = "SELECT NULL::text AS \"PKTABLE_CAT\", pk.table_schema AS \"PKTABLE_SCHEM\","
            + " pk.table_name AS \"PKTABLE_NAME\", pk.column_name AS \"PKCOLUMN_NAME\", NULL::text AS \"FKTABLE_CAT\","
            + " fk.table_schema AS \"FKTABLE_SCHEM\", fk.table_name AS \"FKTABLE_NAME\", fk.column_name AS \"FKCOLUMN_NAME\","
            + " fk.ordinal_position::smallint AS \"KEY_SEQ\", " + rule("rc.update_rule") + " AS \"UPDATE_RULE\", "
            + rule("rc.delete_rule") + " AS \"DELETE_RULE\", rc.constraint_name AS \"FK_NAME\","
            + " rc.unique_constraint_name AS \"PK_NAME\", CASE WHEN tc.is_deferrable = 'NO' THEN " + importedKeyNotDeferrable
            + " WHEN tc.initially_deferred = 'YES' THEN " + importedKeyInitiallyDeferred + " ELSE " + importedKeyInitiallyImmediate
            + " END::smallint AS \"DEFERRABILITY\""
            + " FROM information_schema.referential_constraints rc"
            + " JOIN information_schema.key_column_usage fk ON fk.constraint_name = rc.constraint_name"
            + "  AND fk.constraint_schema = rc.constraint_schema AND fk.table_name = rc.table_name"
            + " JOIN information_schema.table_constraints tc ON tc.constraint_name = fk.constraint_name"
            + "  AND tc.constraint_schema = fk.constraint_schema AND tc.table_schema = fk.table_schema"
            + "  AND tc.table_name = fk.table_name"
            + " JOIN information_schema.key_column_usage pk ON pk.constraint_name = rc.unique_constraint_name"
            + "  AND pk.constraint_schema = rc.unique_constraint_schema"
            + "  AND pk.ordinal_position = fk.position_in_unique_constraint WHERE true";

    private static String rule(String column) {
        return "CASE " + column + " WHEN 'CASCADE' THEN " + importedKeyCascade + " WHEN 'RESTRICT' THEN "
                + importedKeyRestrict + " WHEN 'SET NULL' THEN " + importedKeySetNull + " WHEN 'SET DEFAULT' THEN "
                + importedKeySetDefault + " ELSE " + importedKeyNoAction + " END::smallint";
    }

    // ---- wykonanie ----

    /** Zapytanie budowane z warunków; parametry idą osobno, więc nazwy z cudzysłowami są bezpieczne. */
    private final class Query {
        private final StringBuilder sql;
        private final List<String> params = new ArrayList<>();

        Query(String base) {
            sql = new StringBuilder(base);
        }

        /** Warunek ze wzorcem JDBC ({@code %}, {@code _}, ucieczka {@code \}); NULL i pusty napis = bez warunku, jak w pgjdbc. */
        Query like(String column, String pattern) {
            if (pattern != null && !pattern.isEmpty()) {
                sql.append(" AND ").append(column).append(" LIKE ? ESCAPE '\\'");
                params.add(pattern);
            }
            return this;
        }

        /** Dokładna nazwa; NULL i pusty napis = bez warunku, jak w pgjdbc. */
        Query eq(String column, String value) {
            if (value != null && !value.isEmpty()) {
                sql.append(" AND ").append(column).append(" = ?");
                params.add(value);
            }
            return this;
        }

        Query and(String condition) {
            sql.append(" AND ").append(condition);
            return this;
        }

        ResultSet run(String orderBy) throws SQLException {
            if (orderBy != null) {
                sql.append(" ORDER BY ").append(orderBy);
            }
            return execute(sql.toString(), params.toArray(new String[0]));
        }
    }

    private ResultSet execute(String sql, String... params) throws SQLException {
        PreparedStatement ps = connection.prepareStatement(sql);
        // widoki zmaterializowane widać w `information_schema` tylko w zapytaniach o metadane (jak w pgjdbc, który czyta `pg_class`)
        ((JadeiteStatement) ps).catalog = true;
        try {
            for (int i = 0; i < params.length; i++) {
                ps.setString(i + 1, params[i]);
            }
            ps.closeOnCompletion();
            return ps.executeQuery();
        } catch (SQLException | RuntimeException e) {
            ps.close();
            throw e;
        }
    }

    /** Pusty wynik z podanymi kolumnami (typ tekstowy). */
    private ResultSet empty(String... columns) throws SQLException {
        StringJoiner s = new StringJoiner(", ", "SELECT ", " WHERE false");
        for (String c : columns) {
            s.add("NULL::text AS \"" + c + "\"");
        }
        return execute(s.toString());
    }

    /**
     * Czy katalog z argumentu obejmuje naszą bazę: NULL (bez warunku), pusty napis („bez katalogu” – tak jest w wynikach)
     * albo nazwa bazy. Inny katalog nie ma niczego.
     */
    private static boolean catalogMatches(String catalog) {
        return catalog == null || catalog.isEmpty() || catalog.equals("jadeite");
    }

    // ---- tabele, kolumny, klucze ----

    /** Rodzaje tabel jak w pgjdbc, w kolejności alfabetycznej. */
    private static final String[] TABLE_TYPES = {"MATERIALIZED VIEW", "PARTITIONED TABLE", "TABLE", "TEMPORARY TABLE", "TEMPORARY VIEW", "VIEW"};

    @Override
    public ResultSet getTables(String catalog, String schemaPattern, String tableNamePattern, String[] types) throws SQLException {
        StringJoiner kinds = new StringJoiner(", ", "(", ")").add("''");
        for (String kind : types == null ? TABLE_TYPES : types) {
            for (String known : TABLE_TYPES) {
                if (known.equalsIgnoreCase(kind)) {
                    kinds.add(known.equals("TABLE") ? "'BASE TABLE'" : "'" + known + "'");
                }
            }
        }
        Query q = new Query("SELECT NULL::text AS \"TABLE_CAT\", table_schema AS \"TABLE_SCHEM\", table_name AS \"TABLE_NAME\","
                + " CASE table_type WHEN 'BASE TABLE' THEN 'TABLE' ELSE table_type END AS \"TABLE_TYPE\", k.comment AS \"REMARKS\","
                + " NULL::text AS \"TYPE_CAT\", NULL::text AS \"TYPE_SCHEM\", NULL::text AS \"TYPE_NAME\","
                + " NULL::text AS \"SELF_REFERENCING_COL_NAME\", NULL::text AS \"REF_GENERATION\""
                + " FROM information_schema.tables" + comments("RELATION", "table_schema", "table_name", null)
                + " WHERE table_type IN " + kinds);
        if (!catalogMatches(catalog)) {
            q.and("false");
        }
        // jak wymaga JDBC: po typie, potem schemacie i nazwie
        return q.like("table_schema", schemaPattern).like("table_name", tableNamePattern).run("4, 2, 3");
    }

    @Override
    public ResultSet getColumns(String catalog, String schemaPattern, String tableNamePattern, String columnNamePattern)
            throws SQLException {
        Query q = new Query(COLUMNS);
        if (!catalogMatches(catalog)) {
            q.and("false");
        }
        return q.like("c.table_schema", schemaPattern).like("c.table_name", tableNamePattern)
                .like("c.column_name", columnNamePattern).run("2, 3, 17");
    }

    @Override
    public ResultSet getPrimaryKeys(String catalog, String schema, String table) throws SQLException {
        Query q = new Query("SELECT NULL::text AS \"TABLE_CAT\", k.table_schema AS \"TABLE_SCHEM\", k.table_name AS \"TABLE_NAME\","
                + " k.column_name AS \"COLUMN_NAME\", k.ordinal_position::smallint AS \"KEY_SEQ\", k.constraint_name AS \"PK_NAME\""
                + " FROM information_schema.table_constraints tc JOIN information_schema.key_column_usage k"
                + " ON k.constraint_name = tc.constraint_name AND k.constraint_schema = tc.constraint_schema"
                + " AND k.table_schema = tc.table_schema AND k.table_name = tc.table_name"
                + " WHERE tc.constraint_type = 'PRIMARY KEY'");
        if (!catalogMatches(catalog)) {
            q.and("false");
        }
        return q.eq("k.table_schema", schema).eq("k.table_name", table).run("3, 5");
    }

    @Override
    public ResultSet getImportedKeys(String catalog, String schema, String table) throws SQLException {
        Query q = new Query(KEYS);
        if (!catalogMatches(catalog)) {
            q.and("false");
        }
        return q.eq("fk.table_schema", schema).eq("fk.table_name", table).run("2, 3, 9");
    }

    @Override
    public ResultSet getExportedKeys(String catalog, String schema, String table) throws SQLException {
        Query q = new Query(KEYS);
        if (!catalogMatches(catalog)) {
            q.and("false");
        }
        return q.eq("pk.table_schema", schema).eq("pk.table_name", table).run("6, 7, 9");
    }

    @Override
    public ResultSet getCrossReference(String parentCatalog, String parentSchema, String parentTable, String foreignCatalog,
            String foreignSchema, String foreignTable) throws SQLException {
        Query q = new Query(KEYS);
        if (!catalogMatches(parentCatalog) || !catalogMatches(foreignCatalog)) {
            q.and("false");
        }
        return q.eq("pk.table_schema", parentSchema).eq("pk.table_name", parentTable).eq("fk.table_schema", foreignSchema)
                .eq("fk.table_name", foreignTable).run("6, 7, 9");
    }

    /**
     * Indeksy: klucz główny, UNIQUE i {@code CREATE INDEX} (jak w pgjdbc: część z wyrażeniem ma jego tekst
     * w {@code COLUMN_NAME}, indeks częściowy – warunek w {@code FILTER_CONDITION}).
     */
    @Override
    public ResultSet getIndexInfo(String catalog, String schema, String table, boolean unique, boolean approximate)
            throws SQLException {
        // information_schema nie ma indeksów – lista przychodzi z rdzenia (jd_indexes) i wraca do SQL-a jako VALUES,
        // żeby filtrowanie, kolejność i typy kolumn szły tą samą drogą co w pozostałych metodach
        List<String> rows = new ArrayList<>();
        List<String> values = new ArrayList<>();
        for (Engine.Index ix : connection.engine().indexes(connection.handle())) {
            // od razu tylko szukana tabela: narzędzia pytają o każdą po kolei, a lista obejmuje całą bazę
            if (differs(schema, ix.schema()) || differs(table, ix.table())) {
                continue;
            }
            for (int i = 0; i < ix.parts().size(); i++) {
                rows.add("(?, ?, ?, ?, ?, ?, ?, ?)");
                values.addAll(Arrays.asList(ix.schema(), ix.table(), ix.unique() ? "f" : "t", ix.name(), Integer.toString(i + 1),
                        ix.parts().get(i).text(), ix.parts().get(i).desc() ? "t" : "f", ix.predicate()));
            }
        }
        String from = rows.isEmpty() ? "(VALUES (NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL))" : "(VALUES " + String.join(", ", rows) + ")";
        Query q = new Query("SELECT NULL::text AS \"TABLE_CAT\", v.s::text AS \"TABLE_SCHEM\", v.t::text AS \"TABLE_NAME\","
                + " v.nu::boolean AS \"NON_UNIQUE\", NULL::text AS \"INDEX_QUALIFIER\", v.n::text AS \"INDEX_NAME\","
                + " " + tableIndexOther + "::smallint AS \"TYPE\", v.o::smallint AS \"ORDINAL_POSITION\","
                + " v.c::text AS \"COLUMN_NAME\", CASE WHEN v.d::boolean THEN 'D' ELSE 'A' END AS \"ASC_OR_DESC\","
                + " 0::bigint AS \"CARDINALITY\", 0::bigint AS \"PAGES\", v.f::text AS \"FILTER_CONDITION\""
                + " FROM " + from + " AS v(s, t, nu, n, o, c, d, f) WHERE " + (rows.isEmpty() ? "false" : "true"));
        q.params.addAll(values);
        if (!catalogMatches(catalog)) {
            q.and("false");
        }
        if (unique) {
            q.and("NOT v.nu::boolean");
        }
        return q.run("4, 6, 8");
    }

    /** Czy obiekt o nazwie {@code name} odpada przez warunek {@code wanted} (NULL i pusty napis = bez warunku). */
    private static boolean differs(String wanted, String name) {
        return wanted != null && !wanted.isEmpty() && !wanted.equals(name);
    }

    /** Kolumny klucza głównego, jak w pgjdbc; bez klucza głównego pusty wynik. */
    @Override
    public ResultSet getBestRowIdentifier(String catalog, String schema, String table, int scope, boolean nullable)
            throws SQLException {
        Query q = new Query("SELECT " + scope + "::smallint AS \"SCOPE\", c.column_name AS \"COLUMN_NAME\","
                + " " + jdbcType("c.udt_name", "c.data_type") + " AS \"DATA_TYPE\", COALESCE(c.domain_name, c.udt_name) AS \"TYPE_NAME\","
                + " " + columnSize("c.udt_name", "c.character_maximum_length", "c.numeric_precision") + " AS \"COLUMN_SIZE\","
                + " NULL::integer AS \"BUFFER_LENGTH\","
                + " (" + decimalDigits("c.udt_name", "c.numeric_scale", "c.datetime_precision") + ")::smallint AS \"DECIMAL_DIGITS\","
                + " " + bestRowNotPseudo + "::smallint AS \"PSEUDO_COLUMN\""
                + " FROM information_schema.table_constraints tc JOIN information_schema.key_column_usage k"
                + " ON k.constraint_name = tc.constraint_name AND k.constraint_schema = tc.constraint_schema"
                + " AND k.table_schema = tc.table_schema AND k.table_name = tc.table_name"
                + " JOIN information_schema.columns c ON c.table_schema = k.table_schema AND c.table_name = k.table_name"
                + " AND c.column_name = k.column_name"
                + " WHERE tc.constraint_type = 'PRIMARY KEY'");
        if (!catalogMatches(catalog)) {
            q.and("false");
        }
        return q.eq("k.table_schema", schema).eq("k.table_name", table).run("k.table_schema, k.table_name, k.ordinal_position");
    }

    @Override
    public ResultSet getSchemas() throws SQLException {
        return getSchemas(null, null);
    }

    @Override
    public ResultSet getSchemas(String catalog, String schemaPattern) throws SQLException {
        Query q = new Query("SELECT schema_name AS \"TABLE_SCHEM\", catalog_name AS \"TABLE_CATALOG\""
                + " FROM information_schema.schemata WHERE true");
        if (!catalogMatches(catalog)) {
            q.and("false");
        }
        return q.like("schema_name", schemaPattern).run("1");
    }

    @Override
    public ResultSet getCatalogs() throws SQLException {
        return execute("SELECT 'jadeite' AS \"TABLE_CAT\"");
    }

    @Override
    public ResultSet getTableTypes() throws SQLException {
        return execute("SELECT * FROM (VALUES ('" + String.join("'), ('", TABLE_TYPES) + "')) AS t (\"TABLE_TYPE\")");
    }

    @Override
    public ResultSet getTypeInfo() throws SQLException {
        // nazwa, kod JDBC, precyzja, przedrostek/przyrostek literału, parametry, wielkość liter, bez znaku, skale
        String[][] types = {
            {"bool", "16", "1", null, null, null, "f", "t", "0", "0"},
            {"int2", "5", "5", null, null, null, "f", "f", "0", "0"},
            {"int4", "4", "10", null, null, null, "f", "f", "0", "0"},
            {"int8", "-5", "19", null, null, null, "f", "f", "0", "0"},
            {"float4", "7", "8", null, null, null, "f", "f", "0", "0"},
            {"float8", "8", "17", null, null, null, "f", "f", "0", "0"},
            {"money", "8", "2147483647", "'", "'", null, "f", "f", "0", "0"},
            {"numeric", "2", "1000", null, null, "precision,scale", "f", "f", "0", "1000"},
            {"text", "12", "2147483647", "'", "'", null, "t", "t", "0", "0"},
            {"varchar", "12", "10485760", "'", "'", "max length", "t", "t", "0", "0"},
            {"bpchar", "1", "10485760", "'", "'", "length", "t", "t", "0", "0"},
            {"bytea", "-2", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"date", "91", "13", "'", "'", null, "f", "t", "0", "0"},
            {"time", "92", "15", "'", "'", "precision", "f", "t", "0", "6"},
            {"timetz", "2013", "21", "'", "'", "precision", "f", "t", "0", "6"},
            {"inet", "1111", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"cidr", "1111", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"macaddr", "1111", "17", "'", "'", null, "f", "t", "0", "0"},
            {"macaddr8", "1111", "23", "'", "'", null, "f", "t", "0", "0"},
            {"point", "1111", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"line", "1111", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"lseg", "1111", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"box", "1111", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"path", "1111", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"polygon", "1111", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"circle", "1111", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"timestamp", "93", "29", "'", "'", "precision", "f", "t", "0", "6"},
            {"timestamptz", "2014", "35", "'", "'", "precision", "f", "t", "0", "6"},
            {"uuid", "1111", "36", "'", "'", null, "f", "t", "0", "0"},
            {"json", "1111", "2147483647", "'", "'", null, "t", "t", "0", "0"},
            {"jsonb", "1111", "2147483647", "'", "'", null, "t", "t", "0", "0"},
            {"refcursor", "2012", "2147483647", "'", "'", null, "t", "f", "0", "0"},
            {"xml", "2009", "2147483647", "'", "'", null, "t", "t", "0", "0"},
            {"jsonpath", "1111", "2147483647", "'", "'", null, "t", "t", "0", "0"},
            {"interval", "1111", "49", "'", "'", "precision", "f", "t", "0", "6"},
            {"tsvector", "1111", "2147483647", "'", "'", null, "t", "t", "0", "0"},
            {"tsquery", "1111", "2147483647", "'", "'", null, "t", "t", "0", "0"},
            {"bit", "-7", "83886080", "'", "'", "length", "f", "t", "0", "0"},
            {"varbit", "1111", "83886080", "'", "'", "max length", "f", "t", "0", "0"},
            {"vector", "1111", "16000", "'", "'", "dimensions", "f", "t", "0", "0"},
            {"halfvec", "1111", "16000", "'", "'", "dimensions", "f", "t", "0", "0"},
            {"sparsevec", "1111", "1000000000", "'", "'", "dimensions", "f", "t", "0", "0"},
            {"int4range", "1111", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"int8range", "1111", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"numrange", "1111", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"tsrange", "1111", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"tstzrange", "1111", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"daterange", "1111", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"int4multirange", "1111", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"int8multirange", "1111", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"nummultirange", "1111", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"tsmultirange", "1111", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"tstzmultirange", "1111", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"datemultirange", "1111", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_bool", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_int2", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_int4", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_int8", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_float4", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_float8", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_numeric", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_text", "2003", "2147483647", "'", "'", null, "t", "t", "0", "0"},
            {"_varchar", "2003", "2147483647", "'", "'", null, "t", "t", "0", "0"},
            {"_bpchar", "2003", "2147483647", "'", "'", null, "t", "t", "0", "0"},
            {"_bytea", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_date", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_time", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_timetz", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_inet", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_money", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_xml", "2003", "2147483647", "'", "'", null, "t", "t", "0", "0"},
            {"_cidr", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_macaddr", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_macaddr8", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_point", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_line", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_lseg", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_box", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_path", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_polygon", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_circle", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_timestamp", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_timestamptz", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_uuid", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_json", "2003", "2147483647", "'", "'", null, "t", "t", "0", "0"},
            {"_jsonb", "2003", "2147483647", "'", "'", null, "t", "t", "0", "0"},
            {"_jsonpath", "2003", "2147483647", "'", "'", null, "t", "t", "0", "0"},
            {"_interval", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_tsvector", "2003", "2147483647", "'", "'", null, "t", "t", "0", "0"},
            {"_tsquery", "2003", "2147483647", "'", "'", null, "t", "t", "0", "0"},
            {"_bit", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_varbit", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_vector", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_halfvec", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_sparsevec", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_int4range", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_int8range", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_numrange", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_tsrange", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_tstzrange", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_daterange", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_int4multirange", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_int8multirange", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_nummultirange", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_tsmultirange", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_tstzmultirange", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
            {"_datemultirange", "2003", "2147483647", "'", "'", null, "f", "t", "0", "0"},
        };
        StringJoiner values = new StringJoiner(", ");
        List<String> params = new ArrayList<>();
        for (String[] t : types) {
            values.add("(?::text, " + t[1] + ", " + t[2] + ", ?::text, ?::text, ?::text, '" + t[6] + "'::boolean, '"
                    + t[7] + "'::boolean, " + t[8] + ", " + t[9] + ")");
            params.add(t[0]);
            params.add(t[3]);
            params.add(t[4]);
            params.add(t[5]);
        }
        String sql = "SELECT name AS \"TYPE_NAME\", code AS \"DATA_TYPE\", prec AS \"PRECISION\", prefix AS \"LITERAL_PREFIX\","
                + " suffix AS \"LITERAL_SUFFIX\", params AS \"CREATE_PARAMS\", " + typeNullable + "::smallint AS \"NULLABLE\","
                + " cs AS \"CASE_SENSITIVE\", (CASE WHEN searchable THEN " + typeSearchable + " ELSE " + typePredBasic
                + " END)::smallint AS \"SEARCHABLE\", NOT (code IN (4, -5, 5, 8, 2)) AS \"UNSIGNED_ATTRIBUTE\","
                + " false AS \"FIXED_PREC_SCALE\", false AS \"AUTO_INCREMENT\", name AS \"LOCAL_TYPE_NAME\","
                + " min_scale::smallint AS \"MINIMUM_SCALE\", max_scale::smallint AS \"MAXIMUM_SCALE\","
                + " NULL::integer AS \"SQL_DATA_TYPE\", NULL::integer AS \"SQL_DATETIME_SUB\","
                + " CASE WHEN code IN (4, -5, 5, 8, 2) THEN 10 END AS \"NUM_PREC_RADIX\""
                + " FROM (VALUES " + values + ") AS t(name, code, prec, prefix, suffix, params, cs, searchable, min_scale, max_scale)"
                + " ORDER BY 2, 1";
        return execute(sql, params.toArray(new String[0]));
    }

    // ---- funkcje i procedury (0.9.0, 21i) ----

    @Override
    public ResultSet getProcedures(String catalog, String schemaPattern, String procedureNamePattern) throws SQLException {
        Query q = new Query("SELECT NULL::text AS \"PROCEDURE_CAT\", r.routine_schema AS \"PROCEDURE_SCHEM\","
                + " r.routine_name AS \"PROCEDURE_NAME\", NULL::text AS \"R1\", NULL::text AS \"R2\", NULL::text AS \"R3\","
                + " k.comment AS \"REMARKS\","
                + " CASE WHEN EXISTS (SELECT 1 FROM information_schema.parameters p WHERE p.specific_name = r.specific_name"
                + "   AND p.specific_schema = r.specific_schema"
                + "   AND p.parameter_mode IN ('OUT', 'INOUT')) THEN " + procedureReturnsResult + " ELSE " + procedureNoResult
                + " END::smallint AS \"PROCEDURE_TYPE\", r.specific_name AS \"SPECIFIC_NAME\""
                + " FROM information_schema.routines r" + comments("ROUTINE", "r.routine_schema", "r.specific_name", null)
                + " WHERE r.routine_type = 'PROCEDURE'");
        if (!catalogMatches(catalog)) {
            q.and("false");
        }
        return q.like("r.routine_schema", schemaPattern).like("r.routine_name", procedureNamePattern).run("2, 3, 9");
    }

    @Override
    public ResultSet getProcedureColumns(String catalog, String schemaPattern, String procedureNamePattern,
            String columnNamePattern) throws SQLException {
        String colName = "COALESCE(p.parameter_name, '$' || p.ordinal_position::text)";
        Query q = new Query("SELECT NULL::text AS \"PROCEDURE_CAT\", r.routine_schema AS \"PROCEDURE_SCHEM\","
                + " r.routine_name AS \"PROCEDURE_NAME\", " + colName + " AS \"COLUMN_NAME\","
                + " CASE p.parameter_mode WHEN 'INOUT' THEN " + procedureColumnInOut + " WHEN 'OUT' THEN " + procedureColumnOut
                + " ELSE " + procedureColumnIn + " END::smallint AS \"COLUMN_TYPE\","
                + " " + jdbcType("p.udt_name", "p.data_type") + " AS \"DATA_TYPE\", p.udt_name AS \"TYPE_NAME\","
                + " " + columnSize("p.udt_name", "NULL::integer", "NULL::integer") + " AS \"PRECISION\","
                + " " + columnSize("p.udt_name", "NULL::integer", "NULL::integer") + " AS \"LENGTH\","
                + " " + decimalDigits("p.udt_name", "NULL::integer", "NULL::integer") + "::smallint AS \"SCALE\","
                + " " + radix("p.udt_name") + "::smallint AS \"RADIX\","
                + " " + procedureNullableUnknown + "::smallint AS \"NULLABLE\", NULL::text AS \"REMARKS\","
                + " p.parameter_default AS \"COLUMN_DEF\", NULL::integer AS \"SQL_DATA_TYPE\", NULL::integer AS \"SQL_DATETIME_SUB\","
                + " NULL::integer AS \"CHAR_OCTET_LENGTH\", p.ordinal_position AS \"ORDINAL_POSITION\","
                + " ''::text AS \"IS_NULLABLE\", r.specific_name AS \"SPECIFIC_NAME\""
                + " FROM information_schema.routines r JOIN information_schema.parameters p"
                + " ON p.specific_name = r.specific_name AND p.specific_schema = r.specific_schema"
                + " WHERE r.routine_type = 'PROCEDURE'");
        if (!catalogMatches(catalog)) {
            q.and("false");
        }
        return q.like("r.routine_schema", schemaPattern).like("r.routine_name", procedureNamePattern)
                .like(colName, columnNamePattern).run("2, 3, 20, 18");
    }

    @Override
    public ResultSet getFunctions(String catalog, String schemaPattern, String functionNamePattern) throws SQLException {
        Query q = new Query("SELECT NULL::text AS \"FUNCTION_CAT\", r.routine_schema AS \"FUNCTION_SCHEM\","
                + " r.routine_name AS \"FUNCTION_NAME\", k.comment AS \"REMARKS\","
                + " CASE WHEN r.data_type = 'record' OR (r.data_type = 'USER-DEFINED' AND EXISTS ("
                + "   SELECT 1 FROM information_schema.tables t"
                + "   WHERE t.table_schema = r.type_udt_schema AND t.table_name = r.type_udt_name"
                + " )) THEN " + functionReturnsTable + " ELSE " + functionNoTable
                + " END::smallint AS \"FUNCTION_TYPE\", r.specific_name AS \"SPECIFIC_NAME\""
                + " FROM information_schema.routines r" + comments("ROUTINE", "r.routine_schema", "r.specific_name", null)
                + " WHERE r.routine_type = 'FUNCTION'");
        if (!catalogMatches(catalog)) {
            q.and("false");
        }
        return q.like("r.routine_schema", schemaPattern).like("r.routine_name", functionNamePattern).run("2, 3, 6");
    }

    @Override
    public ResultSet getFunctionColumns(String catalog, String schemaPattern, String functionNamePattern,
            String columnNamePattern) throws SQLException {
        String colName = "COALESCE(p.parameter_name, '$' || p.ordinal_position::text)";
        String ret = "SELECT NULL::text AS \"FUNCTION_CAT\", r.routine_schema AS \"FUNCTION_SCHEM\","
                + " r.routine_name AS \"FUNCTION_NAME\", 'returnValue'::text AS \"COLUMN_NAME\","
                + " " + functionReturn + "::smallint AS \"COLUMN_TYPE\","
                + " " + jdbcType("r.type_udt_name", "r.data_type") + " AS \"DATA_TYPE\", r.type_udt_name AS \"TYPE_NAME\","
                + " " + columnSize("r.type_udt_name", "NULL::integer", "NULL::integer") + " AS \"PRECISION\","
                + " " + columnSize("r.type_udt_name", "NULL::integer", "NULL::integer") + " AS \"LENGTH\","
                + " " + decimalDigits("r.type_udt_name", "NULL::integer", "NULL::integer") + "::smallint AS \"SCALE\","
                + " " + radix("r.type_udt_name") + "::smallint AS \"RADIX\","
                + " " + functionNullableUnknown + "::smallint AS \"NULLABLE\", NULL::text AS \"REMARKS\","
                + " NULL::integer AS \"CHAR_OCTET_LENGTH\", 0 AS \"ORDINAL_POSITION\","
                + " ''::text AS \"IS_NULLABLE\", r.specific_name AS \"SPECIFIC_NAME\""
                + " FROM information_schema.routines r"
                + " WHERE r.routine_type = 'FUNCTION' AND r.data_type IS NOT NULL AND r.data_type NOT IN ('void', 'record')"
                + " AND NOT (r.data_type = 'USER-DEFINED' AND EXISTS ("
                + "   SELECT 1 FROM information_schema.tables t"
                + "   WHERE t.table_schema = r.type_udt_schema AND t.table_name = r.type_udt_name"
                + " ))"
                + " AND NOT EXISTS (SELECT 1 FROM information_schema.parameters p WHERE p.specific_name = r.specific_name"
                + "   AND p.specific_schema = r.specific_schema"
                + "   AND p.parameter_mode IN ('OUT', 'INOUT'))";
        String params = "SELECT NULL::text AS \"FUNCTION_CAT\", r.routine_schema AS \"FUNCTION_SCHEM\","
                + " r.routine_name AS \"FUNCTION_NAME\", " + colName + " AS \"COLUMN_NAME\","
                + " CASE p.parameter_mode WHEN 'INOUT' THEN " + functionColumnInOut + " WHEN 'OUT' THEN " + functionColumnOut
                + " ELSE " + functionColumnIn + " END::smallint AS \"COLUMN_TYPE\","
                + " " + jdbcType("p.udt_name", "p.data_type") + " AS \"DATA_TYPE\", p.udt_name AS \"TYPE_NAME\","
                + " " + columnSize("p.udt_name", "NULL::integer", "NULL::integer") + " AS \"PRECISION\","
                + " " + columnSize("p.udt_name", "NULL::integer", "NULL::integer") + " AS \"LENGTH\","
                + " " + decimalDigits("p.udt_name", "NULL::integer", "NULL::integer") + "::smallint AS \"SCALE\","
                + " " + radix("p.udt_name") + "::smallint AS \"RADIX\","
                + " " + functionNullableUnknown + "::smallint AS \"NULLABLE\", NULL::text AS \"REMARKS\","
                + " NULL::integer AS \"CHAR_OCTET_LENGTH\", p.ordinal_position AS \"ORDINAL_POSITION\","
                + " ''::text AS \"IS_NULLABLE\", r.specific_name AS \"SPECIFIC_NAME\""
                + " FROM information_schema.routines r JOIN information_schema.parameters p"
                + " ON p.specific_name = r.specific_name AND p.specific_schema = r.specific_schema"
                + " WHERE r.routine_type = 'FUNCTION'";
        Query q = new Query("SELECT * FROM (" + ret + " UNION ALL " + params + ") fc WHERE true");
        if (!catalogMatches(catalog)) {
            q.and("false");
        }
        return q.like("fc.\"FUNCTION_SCHEM\"", schemaPattern).like("fc.\"FUNCTION_NAME\"", functionNamePattern)
                .like("fc.\"COLUMN_NAME\"", columnNamePattern).run("2, 3, 17, 15");
    }

    @Override
    public ResultSet getColumnPrivileges(String catalog, String schema, String table, String columnNamePattern)
            throws SQLException {
        return privileges("column_privileges", "column_name AS \"COLUMN_NAME\", ", catalog).eq("table_schema", schema).eq("table_name", table)
                .like("column_name", columnNamePattern).run("4, 7, 6, 5");
    }

    @Override
    public ResultSet getTablePrivileges(String catalog, String schemaPattern, String tableNamePattern) throws SQLException {
        return privileges("table_privileges", "", catalog).like("table_schema", schemaPattern).like("table_name", tableNamePattern)
                .run("2, 3, 6, 5, 4");
    }

    private Query privileges(String from, String column, String catalog) {
        Query q = new Query("SELECT NULL::text AS \"TABLE_CAT\", table_schema AS \"TABLE_SCHEM\", table_name AS \"TABLE_NAME\", " + column
                + "grantor AS \"GRANTOR\", grantee AS \"GRANTEE\", privilege_type AS \"PRIVILEGE\", is_grantable AS \"IS_GRANTABLE\""
                + " FROM information_schema." + from + " WHERE true");
        if (!catalogMatches(catalog)) {
            q.and("false");
        }
        return q;
    }

    // ---- puste: obiektów tego rodzaju nie ma ----

    @Override
    public ResultSet getVersionColumns(String catalog, String schema, String table) throws SQLException {
        return empty("SCOPE", "COLUMN_NAME", "DATA_TYPE", "TYPE_NAME", "COLUMN_SIZE", "BUFFER_LENGTH", "DECIMAL_DIGITS",
                "PSEUDO_COLUMN");
    }

    @Override
    public ResultSet getUDTs(String catalog, String schemaPattern, String typeNamePattern, int[] types) throws SQLException {
        String[] empty = {"TYPE_CAT", "TYPE_SCHEM", "TYPE_NAME", "CLASS_NAME", "DATA_TYPE", "REMARKS", "BASE_TYPE"};
        List<String> parts = new ArrayList<>();
        for (int t : types == null ? new int[] {java.sql.Types.OTHER, java.sql.Types.STRUCT, java.sql.Types.DISTINCT} : types) {
            String part = switch (t) {
                case java.sql.Types.OTHER -> userTypes(t, "'ENUM', 'RANGE', 'BASE'");
                case java.sql.Types.STRUCT -> userTypes(t, "'STRUCTURED'");
                case java.sql.Types.DISTINCT -> "SELECT NULL::text AS \"TYPE_CAT\", domain_schema AS \"TYPE_SCHEM\","
                        + " domain_name AS \"TYPE_NAME\", ''::text AS \"CLASS_NAME\","
                        + " " + t + "::integer AS \"DATA_TYPE\", k.comment AS \"REMARKS\","
                        + " (" + jdbcType("udt_name", "data_type") + ")::smallint AS \"BASE_TYPE\""
                        + " FROM information_schema.domains" + comments("TYPE", "domain_schema", "domain_name", null) + " WHERE true";
                default -> null;
            };
            if (part != null && !parts.contains(part)) {
                parts.add(part);
            }
        }
        if (parts.isEmpty() || !catalogMatches(catalog)) {
            return empty(empty);
        }
        String base = "SELECT * FROM (" + String.join(" UNION ALL ", parts) + ") u WHERE true";
        Query q = new Query(base);
        return q.like("\"TYPE_SCHEM\"", schemaPattern).like("\"TYPE_NAME\"", typeNamePattern).run("5, 2, 3");
    }

    private static String userTypes(int code, String categories) {
        return "SELECT NULL::text AS \"TYPE_CAT\", user_defined_type_schema AS \"TYPE_SCHEM\","
                + " user_defined_type_name AS \"TYPE_NAME\", ''::text AS \"CLASS_NAME\","
                + " " + code + "::integer AS \"DATA_TYPE\", k.comment AS \"REMARKS\", NULL::smallint AS \"BASE_TYPE\""
                + " FROM information_schema.user_defined_types"
                + comments("TYPE", "user_defined_type_schema", "user_defined_type_name", null)
                + " WHERE user_defined_type_category IN (" + categories + ")";
    }

    @Override
    public ResultSet getSuperTypes(String catalog, String schemaPattern, String typeNamePattern) throws SQLException {
        return empty("TYPE_CAT", "TYPE_SCHEM", "TYPE_NAME", "SUPERTYPE_CAT", "SUPERTYPE_SCHEM", "SUPERTYPE_NAME");
    }

    @Override
    public ResultSet getSuperTables(String catalog, String schemaPattern, String tableNamePattern) throws SQLException {
        return empty("TABLE_CAT", "TABLE_SCHEM", "TABLE_NAME", "SUPERTABLE_NAME");
    }

    @Override
    public ResultSet getAttributes(String catalog, String schemaPattern, String typeNamePattern, String attributeNamePattern)
            throws SQLException {
        String type = "a.attribute_udt_name";
        Query q = new Query("SELECT NULL::text AS \"TYPE_CAT\", a.udt_schema AS \"TYPE_SCHEM\", a.udt_name AS \"TYPE_NAME\","
                + " a.attribute_name AS \"ATTR_NAME\", " + jdbcType(type, "a.data_type") + " AS \"DATA_TYPE\", " + type + " AS \"ATTR_TYPE_NAME\","
                + " " + columnSize(type, "a.character_maximum_length", "a.numeric_precision") + " AS \"ATTR_SIZE\","
                + " " + decimalDigits(type, "a.numeric_scale", "a.datetime_precision") + " AS \"DECIMAL_DIGITS\","
                + " " + radix(type) + " AS \"NUM_PREC_RADIX\", " + attributeNullable + " AS \"NULLABLE\", k.comment AS \"REMARKS\","
                + " NULL::text AS \"ATTR_DEF\", NULL::integer AS \"SQL_DATA_TYPE\", NULL::integer AS \"SQL_DATETIME_SUB\","
                + " a.character_octet_length AS \"CHAR_OCTET_LENGTH\", a.ordinal_position AS \"ORDINAL_POSITION\", 'YES'::text AS \"IS_NULLABLE\","
                + " NULL::text AS \"SCOPE_CATALOG\", NULL::text AS \"SCOPE_SCHEMA\", NULL::text AS \"SCOPE_TABLE\", NULL::smallint AS \"SOURCE_DATA_TYPE\""
                + " FROM information_schema.attributes a" + comments("ATTRIBUTE", "a.udt_schema", "a.udt_name", "a.attribute_name") + " WHERE true");
        if (!catalogMatches(catalog)) {
            q.and("false");
        }
        return q.like("a.udt_schema", schemaPattern).like("a.udt_name", typeNamePattern).like("a.attribute_name", attributeNamePattern)
                .run("2, 3, 16");
    }

    @Override
    public ResultSet getClientInfoProperties() throws SQLException {
        return empty("NAME", "MAX_LEN", "DEFAULT_VALUE", "DESCRIPTION");
    }

    @Override
    public ResultSet getPseudoColumns(String catalog, String schemaPattern, String tableNamePattern, String columnNamePattern)
            throws SQLException {
        return empty("TABLE_CAT", "TABLE_SCHEM", "TABLE_NAME", "COLUMN_NAME", "DATA_TYPE", "COLUMN_SIZE", "DECIMAL_DIGITS",
                "NUM_PREC_RADIX", "COLUMN_USAGE", "REMARKS", "CHAR_OCTET_LENGTH", "IS_NULLABLE");
    }

    // ---- produkt i sterownik ----

    @Override
    public String getDatabaseProductName() {
        return "Jadeite";
    }

    @Override
    public String getDatabaseProductVersion() {
        return PRODUCT_VERSION;
    }

    @Override
    public int getDatabaseMajorVersion() {
        return PRODUCT_MAJOR;
    }

    @Override
    public int getDatabaseMinorVersion() {
        return PRODUCT_MINOR;
    }

    @Override
    public String getDriverName() {
        return "Jadeite JDBC Driver";
    }

    @Override
    public String getDriverVersion() {
        return Version.FULL;
    }

    @Override
    public int getDriverMajorVersion() {
        return JadeiteDriver.MAJOR;
    }

    @Override
    public int getDriverMinorVersion() {
        return JadeiteDriver.MINOR;
    }

    @Override
    public int getJDBCMajorVersion() {
        return 4;
    }

    @Override
    public int getJDBCMinorVersion() {
        return 3;
    }

    @Override
    public String getURL() {
        return connection.url();
    }

    @Override
    public String getUserName() {
        return connection.user();
    }

    @Override
    public boolean isReadOnly() throws SQLException {
        return connection.isReadOnly();
    }

    @Override
    public Connection getConnection() {
        return connection;
    }

    // ---- nazwy i składnia (jak w PostgreSQL) ----

    @Override
    public boolean nullsAreSortedHigh() {
        return true; // NULL jest większy od każdej wartości
    }

    @Override
    public boolean nullsAreSortedLow() {
        return false;
    }

    @Override
    public boolean nullsAreSortedAtStart() {
        return false;
    }

    @Override
    public boolean nullsAreSortedAtEnd() {
        return false;
    }

    @Override
    public boolean usesLocalFiles() {
        return true;
    }

    @Override
    public boolean usesLocalFilePerTable() {
        return false;
    }

    @Override
    public boolean supportsMixedCaseIdentifiers() {
        return false;
    }

    @Override
    public boolean storesUpperCaseIdentifiers() {
        return false;
    }

    @Override
    public boolean storesLowerCaseIdentifiers() {
        return true; // nazwy bez cudzysłowu zamieniane na małe litery
    }

    @Override
    public boolean storesMixedCaseIdentifiers() {
        return false;
    }

    @Override
    public boolean supportsMixedCaseQuotedIdentifiers() {
        return true;
    }

    @Override
    public boolean storesUpperCaseQuotedIdentifiers() {
        return false;
    }

    @Override
    public boolean storesLowerCaseQuotedIdentifiers() {
        return false;
    }

    @Override
    public boolean storesMixedCaseQuotedIdentifiers() {
        return false;
    }

    @Override
    public String getIdentifierQuoteString() {
        return "\"";
    }

    @Override
    public String getSQLKeywords() {
        return ""; // słowa spoza SQL:2003; nasze zastrzeżone są wszystkie także w standardzie
    }

    @Override
    public String getNumericFunctions() {
        return "abs,ceil,ceiling,floor,mod,power,round,sign,sqrt,trunc";
    }

    @Override
    public String getStringFunctions() {
        return "char_length,character_length,concat,length,lower,ltrim,position,replace,rtrim,substr,substring,trim,upper";
    }

    @Override
    public String getSystemFunctions() {
        return "coalesce,current_database,current_schema,nullif,version";
    }

    @Override
    public String getTimeDateFunctions() {
        return "current_date,current_time,current_timestamp,date_trunc,extract,localtime,localtimestamp,now";
    }

    @Override
    public String getSearchStringEscape() {
        return "\\";
    }

    @Override
    public String getExtraNameCharacters() {
        return "";
    }

    @Override
    public String getSchemaTerm() {
        return "schema";
    }

    @Override
    public String getProcedureTerm() {
        return "function";
    }

    @Override
    public String getCatalogTerm() {
        return "database";
    }

    @Override
    public boolean isCatalogAtStart() {
        return true;
    }

    @Override
    public String getCatalogSeparator() {
        return ".";
    }

    // ---- możliwości SQL ----

    @Override
    public boolean allProceduresAreCallable() {
        return true;
    }

    @Override
    public boolean allTablesAreSelectable() {
        return true;
    }

    @Override
    public boolean supportsAlterTableWithAddColumn() {
        return true;
    }

    @Override
    public boolean supportsAlterTableWithDropColumn() {
        return true;
    }

    @Override
    public boolean supportsColumnAliasing() {
        return true;
    }

    @Override
    public boolean nullPlusNonNullIsNull() {
        return true;
    }

    @Override
    public boolean supportsConvert() {
        return false;
    }

    @Override
    public boolean supportsConvert(int fromType, int toType) {
        return false;
    }

    @Override
    public boolean supportsTableCorrelationNames() {
        return true;
    }

    @Override
    public boolean supportsDifferentTableCorrelationNames() {
        return false;
    }

    @Override
    public boolean supportsExpressionsInOrderBy() {
        return true;
    }

    @Override
    public boolean supportsOrderByUnrelated() {
        return true;
    }

    @Override
    public boolean supportsGroupBy() {
        return true;
    }

    @Override
    public boolean supportsGroupByUnrelated() {
        return true;
    }

    @Override
    public boolean supportsGroupByBeyondSelect() {
        return true;
    }

    @Override
    public boolean supportsLikeEscapeClause() {
        return true;
    }

    @Override
    public boolean supportsMultipleResultSets() {
        return true;
    }

    @Override
    public boolean supportsMultipleTransactions() {
        return true;
    }

    @Override
    public boolean supportsNonNullableColumns() {
        return true;
    }

    @Override
    public boolean supportsMinimumSQLGrammar() {
        return true;
    }

    @Override
    public boolean supportsCoreSQLGrammar() {
        return false;
    }

    @Override
    public boolean supportsExtendedSQLGrammar() {
        return false;
    }

    @Override
    public boolean supportsANSI92EntryLevelSQL() {
        return true;
    }

    @Override
    public boolean supportsANSI92IntermediateSQL() {
        return false;
    }

    @Override
    public boolean supportsANSI92FullSQL() {
        return false;
    }

    @Override
    public boolean supportsIntegrityEnhancementFacility() {
        return true;
    }

    @Override
    public boolean supportsOuterJoins() {
        return true;
    }

    @Override
    public boolean supportsFullOuterJoins() {
        return true;
    }

    @Override
    public boolean supportsLimitedOuterJoins() {
        return true;
    }

    @Override
    public boolean supportsSchemasInDataManipulation() {
        return true;
    }

    @Override
    public boolean supportsSchemasInProcedureCalls() {
        return true;
    }

    @Override
    public boolean supportsSchemasInTableDefinitions() {
        return true;
    }

    @Override
    public boolean supportsSchemasInIndexDefinitions() {
        return true;
    }

    @Override
    public boolean supportsSchemasInPrivilegeDefinitions() {
        return false;
    }

    @Override
    public boolean supportsCatalogsInDataManipulation() {
        return false;
    }

    @Override
    public boolean supportsCatalogsInProcedureCalls() {
        return false;
    }

    @Override
    public boolean supportsCatalogsInTableDefinitions() {
        return false;
    }

    @Override
    public boolean supportsCatalogsInIndexDefinitions() {
        return false;
    }

    @Override
    public boolean supportsCatalogsInPrivilegeDefinitions() {
        return false;
    }

    @Override
    public boolean supportsPositionedDelete() {
        return false;
    }

    @Override
    public boolean supportsPositionedUpdate() {
        return false;
    }

    @Override
    public boolean supportsSelectForUpdate() {
        return true;
    }

    @Override
    public boolean supportsStoredProcedures() {
        return true;
    }

    @Override
    public boolean supportsSubqueriesInComparisons() {
        return true;
    }

    @Override
    public boolean supportsSubqueriesInExists() {
        return true;
    }

    @Override
    public boolean supportsSubqueriesInIns() {
        return true;
    }

    @Override
    public boolean supportsSubqueriesInQuantifieds() {
        return true;
    }

    @Override
    public boolean supportsCorrelatedSubqueries() {
        return true;
    }

    @Override
    public boolean supportsUnion() {
        return true;
    }

    @Override
    public boolean supportsUnionAll() {
        return true;
    }

    @Override
    public boolean supportsOpenCursorsAcrossCommit() {
        return false;
    }

    @Override
    public boolean supportsOpenCursorsAcrossRollback() {
        return false;
    }

    @Override
    public boolean supportsOpenStatementsAcrossCommit() {
        return true;
    }

    @Override
    public boolean supportsOpenStatementsAcrossRollback() {
        return true;
    }

    // ---- limity (0 = brak albo nieznany) ----

    @Override
    public int getMaxBinaryLiteralLength() {
        return 0;
    }

    @Override
    public int getMaxCharLiteralLength() {
        return 0;
    }

    @Override
    public int getMaxColumnNameLength() {
        return 0;
    }

    @Override
    public int getMaxColumnsInGroupBy() {
        return 0;
    }

    @Override
    public int getMaxColumnsInIndex() {
        return 0;
    }

    @Override
    public int getMaxColumnsInOrderBy() {
        return 0;
    }

    @Override
    public int getMaxColumnsInSelect() {
        return 0;
    }

    @Override
    public int getMaxColumnsInTable() {
        return 0;
    }

    @Override
    public int getMaxConnections() {
        return 0;
    }

    @Override
    public int getMaxCursorNameLength() {
        return 0;
    }

    @Override
    public int getMaxIndexLength() {
        return 512; // klucz indeksu (MAX_KEY_SIZE)
    }

    @Override
    public int getMaxSchemaNameLength() {
        return 0;
    }

    @Override
    public int getMaxProcedureNameLength() {
        return 0;
    }

    @Override
    public int getMaxCatalogNameLength() {
        return 0;
    }

    @Override
    public int getMaxRowSize() {
        return 0;
    }

    @Override
    public boolean doesMaxRowSizeIncludeBlobs() {
        return false;
    }

    @Override
    public int getMaxStatementLength() {
        return 0;
    }

    @Override
    public int getMaxStatements() {
        return 0;
    }

    @Override
    public int getMaxTableNameLength() {
        return 0;
    }

    @Override
    public int getMaxTablesInSelect() {
        return 0;
    }

    @Override
    public int getMaxUserNameLength() {
        return 0;
    }

    // ---- transakcje i wyniki ----

    @Override
    public int getDefaultTransactionIsolation() {
        return Connection.TRANSACTION_READ_COMMITTED;
    }

    @Override
    public boolean supportsTransactions() {
        return true;
    }

    @Override
    public boolean supportsTransactionIsolationLevel(int level) {
        return level == Connection.TRANSACTION_READ_UNCOMMITTED || level == Connection.TRANSACTION_READ_COMMITTED
                || level == Connection.TRANSACTION_REPEATABLE_READ || level == Connection.TRANSACTION_SERIALIZABLE;
    }

    @Override
    public boolean supportsDataDefinitionAndDataManipulationTransactions() {
        return true; // CREATE/ALTER/DROP w transakcji, z rollbackiem
    }

    @Override
    public boolean supportsDataManipulationTransactionsOnly() {
        return false;
    }

    @Override
    public boolean dataDefinitionCausesTransactionCommit() {
        return false;
    }

    @Override
    public boolean dataDefinitionIgnoredInTransactions() {
        return false;
    }

    @Override
    public boolean supportsResultSetType(int type) {
        return type == ResultSet.TYPE_FORWARD_ONLY || type == ResultSet.TYPE_SCROLL_INSENSITIVE;
    }

    @Override
    public boolean supportsResultSetConcurrency(int type, int concurrency) {
        return supportsResultSetType(type) && concurrency == ResultSet.CONCUR_READ_ONLY;
    }

    @Override
    public boolean ownUpdatesAreVisible(int type) {
        return false;
    }

    @Override
    public boolean ownDeletesAreVisible(int type) {
        return false;
    }

    @Override
    public boolean ownInsertsAreVisible(int type) {
        return false;
    }

    @Override
    public boolean othersUpdatesAreVisible(int type) {
        return false;
    }

    @Override
    public boolean othersDeletesAreVisible(int type) {
        return false;
    }

    @Override
    public boolean othersInsertsAreVisible(int type) {
        return false;
    }

    @Override
    public boolean updatesAreDetected(int type) {
        return false;
    }

    @Override
    public boolean deletesAreDetected(int type) {
        return false;
    }

    @Override
    public boolean insertsAreDetected(int type) {
        return false;
    }

    @Override
    public boolean supportsBatchUpdates() {
        return true;
    }

    @Override
    public boolean supportsSavepoints() {
        return true;
    }

    @Override
    public boolean supportsNamedParameters() {
        return true;
    }

    @Override
    public boolean supportsMultipleOpenResults() {
        return false;
    }

    @Override
    public boolean supportsGetGeneratedKeys() {
        return true;
    }

    @Override
    public boolean supportsResultSetHoldability(int holdability) {
        return holdability == ResultSet.HOLD_CURSORS_OVER_COMMIT;
    }

    @Override
    public int getResultSetHoldability() {
        return ResultSet.HOLD_CURSORS_OVER_COMMIT;
    }

    @Override
    public int getSQLStateType() {
        return sqlStateSQL;
    }

    @Override
    public boolean locatorsUpdateCopy() {
        return true; // Blob i Clob to kopie
    }

    @Override
    public boolean supportsStatementPooling() {
        return false;
    }

    @Override
    public RowIdLifetime getRowIdLifetime() {
        return RowIdLifetime.ROWID_UNSUPPORTED;
    }

    @Override
    public boolean supportsStoredFunctionsUsingCallSyntax() {
        return true;
    }

    @Override
    public boolean supportsRefCursors() {
        return true;
    }

    @Override
    public boolean autoCommitFailureClosesAllResultSets() {
        return false;
    }

    @Override
    public boolean generatedKeyAlwaysReturned() {
        return true;
    }

    @Override
    public <T> T unwrap(Class<T> iface) throws SQLException {
        if (iface != null && iface.isInstance(this)) {
            return iface.cast(this);
        }
        throw new SQLException("not a wrapper for " + (iface == null ? "null" : iface.getName()), "HY000");
    }

    @Override
    public boolean isWrapperFor(Class<?> iface) {
        return iface != null && iface.isInstance(this);
    }
}
