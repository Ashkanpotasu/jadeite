package io.github.ashkanpotasu.jadeite.liquibase;

import liquibase.CatalogAndSchema;
import liquibase.database.DatabaseConnection;
import liquibase.database.core.PostgresDatabase;
import liquibase.database.jvm.JdbcConnection;
import liquibase.exception.DatabaseException;
import liquibase.exception.LiquibaseException;
import liquibase.precondition.PreconditionFactory;
import liquibase.snapshot.SnapshotControl;

/**
 * Obsługa Jadeite w Liquibase 4 (Spring Boot 3). Liquibase 4 nie ma wspólnej klasy dla rodziny PostgreSQL: składnię SQL
 * włącza tylko dla {@link PostgresDatabase}, a razem z nią zapytania o wnętrze PostgreSQL. Te zapytania zamienia
 * {@link CatalogQueries} na {@code information_schema}. W Liquibase 5 tej klasy nie używamy, działa {@link JadeiteDatabase}.
 */
public final class JadeiteLiquibase4Database extends PostgresDatabase {
    static {
        if (!Support.LIQUIBASE_5) {
            // jak w JadeiteDatabase: zastępuje wbudowany columnExists
            PreconditionFactory.getInstance().register(new JadeiteColumnExistsPrecondition());
        }
    }

    public JadeiteLiquibase4Database() {
        setCurrentDateTimeFunction("now()");
        unmodifiableDataTypes.addAll(Support.TYPES);
    }

    @Override
    public boolean isCorrectDatabaseImplementation(DatabaseConnection conn) throws DatabaseException {
        return !Support.LIQUIBASE_5 && Support.PRODUCT_NAME.equalsIgnoreCase(conn.getDatabaseProductName());
    }

    @Override
    public void setConnection(DatabaseConnection conn) {
        boolean jdbc = conn instanceof JdbcConnection;
        super.setConnection(jdbc ? new JdbcConnection(CatalogQueries.translate(((JdbcConnection) conn).getUnderlyingConnection())) : conn);
    }

    /** {@link Support#dropPartitioned} */
    @Override
    public void dropDatabaseObjects(CatalogAndSchema schema) throws LiquibaseException {
        Support.dropPartitioned(this, schema, table -> true);
        super.dropDatabaseObjects(schema);
    }

    /** To samo z filtrem obiektów ({@code excludeObjects}). W 4.9 tej metody jeszcze nie ma. */
    @Override
    public void dropDatabaseObjects(CatalogAndSchema schema, SnapshotControl control) throws LiquibaseException {
        Support.dropPartitioned(this, schema, table -> control == null || control.shouldInclude(table));
        super.dropDatabaseObjects(schema, control);
    }

    @Override
    public int getPriority() {
        return PRIORITY_DATABASE;
    }

    @Override
    public String getShortName() {
        return Support.SHORT_NAME;
    }

    @Override
    protected String getDefaultDatabaseProductName() {
        return Support.PRODUCT_NAME;
    }

    @Override
    public Integer getDefaultPort() {
        return null; // baza wbudowana, bez sieci
    }

    @Override
    public String getDefaultDriver(String url) {
        return Support.driver(url);
    }

    @Override
    protected String getConnectionSchemaName() {
        return Support.currentSchema(getConnection());
    }

    @Override
    public boolean useSerialDatatypes() {
        return false;
    }

    @Override
    protected String getAutoIncrementClause(String generationType, Boolean defaultOnNull) {
        return Support.autoIncrement(generationType);
    }

    @Override
    public String generatePrimaryKeyName(String tableName) {
        return Support.primaryKeyName(tableName);
    }

    /** {@link Support#isCommitAfterError} */
    @Override
    public void commit() throws DatabaseException {
        try {
            super.commit();
        } catch (DatabaseException e) {
            if (!Support.isCommitAfterError(e)) {
                throw e;
            }
        }
    }

    @Override
    public int getMaxFractionalDigitsForTimestamp() {
        return 6;
    }

    @Override
    public boolean supportsInitiallyDeferrableColumns() {
        return true;
    }

    @Override
    public boolean supportsTablespaces() {
        return false;
    }
}
