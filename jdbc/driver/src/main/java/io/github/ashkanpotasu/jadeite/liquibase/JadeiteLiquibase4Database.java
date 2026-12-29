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
 * Liquibase 4 database implementation for Jadeite (for Liquibase 5 see {@link JadeiteDatabase}).
 * Rewrites PostgreSQL catalog introspection queries to standard {@code information_schema} metadata.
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

    /** {@link Support#dropFamilies} */
    @Override
    public void dropDatabaseObjects(CatalogAndSchema schema) throws LiquibaseException {
        Support.dropFamilies(this, schema, table -> true);
        super.dropDatabaseObjects(schema);
    }

    /** Drops filtered table families (not present in Liquibase 4.9). */
    @Override
    public void dropDatabaseObjects(CatalogAndSchema schema, SnapshotControl control) throws LiquibaseException {
        Support.dropFamilies(this, schema, table -> control == null || control.shouldInclude(table));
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
