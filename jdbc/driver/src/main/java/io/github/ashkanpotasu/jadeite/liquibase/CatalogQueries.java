package io.github.ashkanpotasu.jadeite.liquibase;

import java.lang.reflect.InvocationHandler;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Proxy;
import java.sql.Connection;
import java.sql.DatabaseMetaData;
import java.sql.PreparedStatement;
import java.sql.Statement;

/**
 * Zapytania, którymi Liquibase 4 czyta wnętrze PostgreSQL ({@code pg_class} itd.), zamienione na {@code information_schema}.
 * Liquibase ma je wpisane w środku klas, których nie da się podmienić, dlatego robi to połączenie podawane Liquibase.
 * Rozpoznajemy tylko zapytania samego Liquibase; SQL z changelogu użytkownika, który czyta {@code pg_class}, dalej kończy się
 * czytelnym błędem.
 */
final class CatalogQueries {
    private CatalogQueries() {
    }

    static Connection translate(Connection connection) {
        return proxy(Connection.class, (proxy, method, args) -> {
            boolean prepares = method.getName().equals("prepareStatement");
            if (prepares) {
                args[0] = translate((String) args[0]);
            }
            Object result = call(connection, method, args);
            return method.getName().equals("createStatement") ? translate((Statement) result) : result;
        });
    }

    /** Liquibase 5 pyta o tabele partycjonowane tylko prawdziwy PostgreSQL, a u nas o samo {@code TABLE}; dokładamy je do odpowiedzi. */
    static Connection withPartitioned(Connection connection) {
        return proxy(Connection.class, (proxy, method, args) -> {
            Object result = call(connection, method, args);
            return method.getName().equals("getMetaData") ? withPartitioned((DatabaseMetaData) result) : result;
        });
    }

    private static DatabaseMetaData withPartitioned(DatabaseMetaData data) {
        return proxy(DatabaseMetaData.class, (proxy, method, args) -> {
            if (method.getName().equals("getTables") && args[3] instanceof String[] types && types.length == 1 && types[0].equals("TABLE")) {
                args[3] = new String[] {"TABLE", "PARTITIONED TABLE"};
            }
            return call(data, method, args);
        });
    }

    private static Statement translate(Statement statement) {
        return proxy(Statement.class, (proxy, method, args) -> {
            if (method.getName().startsWith("execute") && args != null && args[0] instanceof String sql) {
                args[0] = translate(sql);
            }
            return call(statement, method, args);
        });
    }

    static String translate(String sql) {
        if (!sql.contains("pg_")) {
            return sql;
        }
        // ustawienie EnterpriseDB, sprawdzane przy każdym połączeniu
        if (sql.startsWith("select setting from pg_settings where name = 'edb_redwood_date'")) {
            return "SELECT NULL::text AS setting WHERE false";
        }
        // rodzaj indeksu (btree, gin...), tylko do opisu schematu w generateChangelog
        if (sql.startsWith("SELECT ns.nspname as TABLE_SCHEM, tab.relname as TABLE_NAME, cls.relname as INDEX_NAME")) {
            return "SELECT NULL::text AS \"TABLE_SCHEM\" WHERE false";
        }
        // początek i krok kolumn IDENTITY
        if (sql.startsWith("SELECT     ns.nspname as SCHEMA_NAME,     td.relname as TABLE_NAME,     pa.attname as COLUMN_NAME")) {
            return "SELECT table_schema AS schema_name, table_name, column_name, identity_start::bigint AS start_value, "
                    + "identity_increment::bigint AS increment_by FROM information_schema.columns WHERE is_identity = 'YES'";
        }
        // warunek sequenceExists: parametry schemat i nazwa
        if (sql.startsWith("SELECT c.relname FROM pg_class c JOIN pg_namespace ns") && sql.contains("relkind = 'S'")) {
            return "SELECT sequence_name FROM information_schema.sequences WHERE sequence_schema = ? AND sequence_name ILIKE ?";
        }
        return sql;
    }

    private static Object call(Object target, java.lang.reflect.Method method, Object[] args) throws Throwable {
        try {
            return method.invoke(target, args);
        } catch (InvocationTargetException e) {
            throw e.getCause();
        }
    }

    private static <T> T proxy(Class<T> type, InvocationHandler handler) {
        return type.cast(Proxy.newProxyInstance(CatalogQueries.class.getClassLoader(), new Class<?>[] {type}, handler));
    }
}
