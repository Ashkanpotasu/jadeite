package io.github.ashkanpotasu.jadeite.liquibase;

import java.nio.charset.StandardCharsets;
import java.sql.Connection;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Statement;
import java.util.ArrayList;
import java.util.List;
import java.util.function.Predicate;

import liquibase.CatalogAndSchema;
import liquibase.database.Database;
import liquibase.database.DatabaseConnection;
import liquibase.database.jvm.JdbcConnection;
import liquibase.exception.DatabaseException;
import liquibase.structure.core.Table;

/**
 * Wspólna część {@link JadeiteDatabase} (Liquibase 5) i {@link JadeiteLiquibase4Database}. Nie odwołuje się do żadnej z tych
 * klas wprost: w Liquibase 4 pierwsza się nie ładuje, bo nie ma tam jej nadklasy.
 */
final class Support {
    static final String SHORT_NAME = "jadeite";
    static final String PRODUCT_NAME = "Jadeite";

    /** Czy działa Liquibase 5 (tam jest klasa, po której dziedziczy {@link JadeiteDatabase})? */
    static final boolean LIQUIBASE_5 = exists("liquibase.database.core.AbstractPostgresDatabase");

    /** Typy, których Liquibase nie przerabia na „swoje” odpowiedniki. */
    static final List<String> TYPES = List.of("bool", "int2", "int4", "int8", "float4", "float8", "bytea", "date",
            "timestamptz", "timetz", "text", "uuid", "json", "jsonb", "jsonpath", "bpchar");

    private static final String IN_FAILED_TRANSACTION = "25P02";

    /** Długość nazwy jak w PostgreSQL (63 bajty) – dotyczy nazw kluczy głównych tworzonych przez Liquibase. */
    private static final int MAX_NAME_BYTES = 63;

    private Support() {
    }

    static boolean isJadeite(Database database) {
        return database != null && SHORT_NAME.equals(database.getShortName());
    }

    static String driver(String url) {
        return url.startsWith("jdbc:jadeite:") ? "io.github.ashkanpotasu.jadeite.JadeiteDriver" : null;
    }

    static String autoIncrement(String generationType) {
        return "GENERATED " + (generationType == null || generationType.isBlank() ? "BY DEFAULT" : generationType) + " AS IDENTITY";
    }

    /** Nazwa klucza głównego jak w PostgreSQL: {@code <tabela>_pkey}, najwyżej 63 bajty. */
    static String primaryKeyName(String tableName) {
        String suffix = "_pkey";
        String base = tableName;
        while (base.getBytes(StandardCharsets.UTF_8).length + suffix.length() > MAX_NAME_BYTES) {
            base = base.substring(0, base.offsetByCodePoints(base.length(), -1));
        }
        return base + suffix;
    }

    /**
     * Czy to {@code commit} po błędzie zapytania, który Liquibase sam złapał (np. sprawdza tabelę blokady, której jeszcze nie
     * ma, w {@code updateSql})? W PostgreSQL taki {@code COMMIT} po cichu staje się {@code ROLLBACK}, a pgjdbc nie zgłasza
     * błędu. Sterownik Jadeite zgłasza wtedy 25P02 (ciche wycofanie łatwo przeoczyć) – tylko dla Liquibase zachowujemy się
     * jak PostgreSQL; transakcja jest już wycofana. Błąd migracji przerywa Liquibase, zanim dojdzie do {@code commit}.
     */
    static boolean isCommitAfterError(DatabaseException e) {
        Throwable cause = e;
        while (cause instanceof DatabaseException) { // Liquibase 4.9 opakowuje błąd dwa razy
            cause = cause.getCause();
        }
        return cause instanceof SQLException sql && IN_FAILED_TRANSACTION.equals(sql.getSQLState());
    }

    /** Bieżący schemat połączenia przez {@code Connection.getSchema()} (zwykły SELECT, bez {@code CallableStatement}). */
    static String currentSchema(DatabaseConnection conn) {
        if (!(conn instanceof JdbcConnection jdbc)) {
            return "public";
        }
        try {
            String schema = jdbc.getUnderlyingConnection().getSchema();
            return schema != null ? schema : "public";
        } catch (SQLException e) {
            return "public";
        }
    }

    /**
     * Usuwa tabele partycjonowane razem z ich partycjami i tabele, z których dziedziczą inne, razem z nimi. {@code dropAll} usuwa każdą tabelę
     * osobną instrukcją, więc gdyby najpierw zniknęła główna, następna próbowałaby usunąć partycję albo dziecko, których już nie ma.
     */
    static void dropFamilies(Database database, CatalogAndSchema where, Predicate<Table> wanted) throws DatabaseException {
        if (!(database.getConnection() instanceof JdbcConnection jdbc)) {
            return;
        }
        String schema = where.customize(database).getSchemaName();
        schema = schema != null ? schema : database.getDefaultSchemaName();
        Connection connection = jdbc.getUnderlyingConnection();
        try (Statement s = connection.createStatement()) {
            List<String> names = new ArrayList<>();
            try (PreparedStatement parents = connection.prepareStatement("SELECT relname FROM pg_catalog.pg_class c"
                    + " JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace WHERE nspname = ? AND (relkind = 'p' OR relkind = 'r' AND relhassubclass)")) {
                parents.setString(1, schema);
                try (ResultSet rs = parents.executeQuery()) {
                    while (rs.next()) {
                        String name = rs.getString(1);
                        if (wanted.test(new Table(null, schema, name))) {
                            names.add(name);
                        }
                    }
                }
            }
            for (String name : names) {
                s.execute("DROP TABLE IF EXISTS " + database.escapeTableName(null, schema, name) + " CASCADE");
            }
            if (!connection.getAutoCommit()) {
                connection.commit(); // reszta dropAll zaczyna od wycofania transakcji
            }
        } catch (SQLException e) {
            throw new DatabaseException(e);
        }
    }

    private static boolean exists(String name) {
        try {
            Class.forName(name, false, Support.class.getClassLoader());
            return true;
        } catch (ClassNotFoundException e) {
            return false;
        }
    }
}
