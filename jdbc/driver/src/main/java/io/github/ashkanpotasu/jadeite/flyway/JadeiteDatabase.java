package io.github.ashkanpotasu.jadeite.flyway;

import org.flywaydb.core.api.configuration.Configuration;
import org.flywaydb.core.internal.database.base.Database;
import org.flywaydb.core.internal.database.base.Table;
import org.flywaydb.core.internal.jdbc.JdbcConnectionFactory;
import org.flywaydb.core.internal.jdbc.StatementInterceptor;

/** Baza dla Flyway: DDL w transakcjach (jak w PostgreSQL), jedno połączenie, bo pisarz jest jeden na bazę. */
final class JadeiteDatabase extends Database<JadeiteConnection> {
    JadeiteDatabase(Configuration configuration, JdbcConnectionFactory factory, StatementInterceptor interceptor) {
        super(configuration, factory, interceptor);
    }

    @Override
    protected JadeiteConnection doGetConnection(java.sql.Connection connection) {
        return new JadeiteConnection(this, connection);
    }

    @Override
    public void ensureSupported(Configuration configuration) {
        // każda wersja Jadeite ze sterownikiem w tym samym JAR-ze
    }

    // Trzy metody starszych wersji Flyway (tam abstrakcyjne). W nowej ich nie ma, więc bez @Override.

    /** Flyway 8 i 9: {@link #ensureSupported(Configuration)} bez argumentu. */
    public void ensureSupported() {
    }

    /** Flyway 8. */
    public boolean supportsChangingCurrentSchema() {
        return true;
    }

    /** Flyway 8.0 (Spring Boot 2.6): od 8.5 klasa bazowa cytuje identyfikatory sama. */
    public String doQuote(String identifier) {
        return '"' + identifier.replace("\"", "\"\"") + '"';
    }

    @Override
    protected String doGetCurrentUser() throws java.sql.SQLException {
        return getMainConnection().getJdbcTemplate().queryForString("SELECT current_user");
    }

    @Override
    public boolean supportsDdlTransactions() {
        return true;
    }

    @Override
    public String getBooleanTrue() {
        return "TRUE";
    }

    @Override
    public String getBooleanFalse() {
        return "FALSE";
    }

    @Override
    public boolean catalogIsSchema() {
        return false;
    }

    /**
     * Jedno połączenie na migracje i tabelę historii. Przy dwóch połączeniu z blokadą tabeli historii (pisarz) drugie
     * czekałoby na nie do {@code busyTimeout} – tak samo robi Flyway dla SQLite.
     */
    @Override
    public boolean useSingleConnection() {
        return true;
    }

    @Override
    @SuppressWarnings("rawtypes") // tak jest w klasie bazowej Flyway
    public String getRawCreateScript(Table table, boolean baseline) {
        return "CREATE TABLE " + table + " (\n"
                + "    \"installed_rank\" INT NOT NULL CONSTRAINT \"" + table.getName() + "_pk\" PRIMARY KEY,\n"
                + "    \"version\" VARCHAR(50),\n"
                + "    \"description\" VARCHAR(200) NOT NULL,\n"
                + "    \"type\" VARCHAR(20) NOT NULL,\n"
                + "    \"script\" VARCHAR(1000) NOT NULL,\n"
                + "    \"checksum\" INTEGER,\n"
                + "    \"installed_by\" VARCHAR(100) NOT NULL,\n"
                + "    \"installed_on\" TIMESTAMP NOT NULL DEFAULT now(),\n"
                + "    \"execution_time\" INTEGER NOT NULL,\n"
                + "    \"success\" BOOLEAN NOT NULL\n"
                + ");\n"
                + (baseline ? getBaselineStatement(table) + ";\n" : "")
                + "CREATE INDEX \"" + table.getName() + "_s_idx\" ON " + table + " (\"success\");";
    }
}
