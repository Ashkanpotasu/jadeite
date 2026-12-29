package io.github.ashkanpotasu.jadeite.liquibase;

import liquibase.CatalogAndSchema;
import liquibase.database.DatabaseConnection;
import liquibase.database.core.AbstractPostgresDatabase;
import liquibase.database.jvm.JdbcConnection;
import liquibase.exception.DatabaseException;
import liquibase.exception.LiquibaseException;
import liquibase.precondition.PreconditionFactory;
import liquibase.snapshot.SnapshotControl;
import liquibase.structure.DatabaseObject;
import liquibase.structure.core.Table;

/**
 * Liquibase 5 database implementation for Jadeite (for Liquibase 4 see {@link JadeiteLiquibase4Database}),
 * discovered automatically via {@link java.util.ServiceLoader}.
 *
 * <p>Extends {@link AbstractPostgresDatabase} to reuse PostgreSQL SQL syntax without relying on
 * PostgreSQL-specific system catalogs ({@code pg_class}, {@code pg_index}, {@code pg_sequence}).
 * Changelog {@code dbms} name: {@code jadeite}.
 */
public final class JadeiteDatabase extends AbstractPostgresDatabase {
    static final String PRODUCT_NAME = Support.PRODUCT_NAME;

    static {
        // Zastępuje wbudowany columnExists (pytający o pg_attribute); fabryka bierze ostatnią rejestrację pod nazwą.
        // Bazy Liquibase powstają przed czytaniem changelogu, więc warunek jest na miejscu, zanim ktoś go użyje.
        PreconditionFactory.getInstance().register(new JadeiteColumnExistsPrecondition());
    }

    public JadeiteDatabase() {
        setCurrentDateTimeFunction("now()");
        sequenceNextValueFunction = "nextval('%s')";
        sequenceCurrentValueFunction = "currval('%s')";
        unmodifiableDataTypes.addAll(Support.TYPES);
    }

    @Override
    public boolean isCorrectDatabaseImplementation(DatabaseConnection conn) throws DatabaseException {
        return PRODUCT_NAME.equalsIgnoreCase(conn.getDatabaseProductName());
    }

    /** Wraps JDBC connections so partitioned tables are included in catalog metadata. */
    @Override
    public void setConnection(DatabaseConnection conn) {
        boolean jdbc = conn instanceof JdbcConnection;
        super.setConnection(jdbc ? new JdbcConnection(CatalogQueries.withPartitioned(((JdbcConnection) conn).getUnderlyingConnection())) : conn);
    }

    /** Drops table families before delegating to {@link AbstractPostgresDatabase#dropDatabaseObjects(CatalogAndSchema)}. */
    @Override
    public void dropDatabaseObjects(CatalogAndSchema schema) throws LiquibaseException {
        Support.dropFamilies(this, schema, table -> true);
        super.dropDatabaseObjects(schema);
    }

    /** Drops filtered table families before delegating to {@link AbstractPostgresDatabase#dropDatabaseObjects(CatalogAndSchema, SnapshotControl)}. */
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
        return PRODUCT_NAME;
    }

    @Override
    public Integer getDefaultPort() {
        return null; // baza wbudowana, bez sieci
    }

    @Override
    public String getDefaultDriver(String url) {
        return Support.driver(url);
    }

    /** Reads the current schema via {@code current_schema()}. */
    @Override
    protected String getConnectionSchemaName() {
        return Support.currentSchema(getConnection());
    }

    /** Always emits {@code IDENTITY} columns instead of {@code serial}. */
    @Override
    public boolean useSerialDatatypes() {
        return false;
    }

    @Override
    protected String getAutoIncrementClause(String generationType, Boolean defaultOnNull) {
        return Support.autoIncrement(generationType);
    }

    /** Generates PostgreSQL-style primary key names ({@code <table>_pkey}, up to 63 bytes). */
    @Override
    public String generatePrimaryKeyName(String tableName) {
        return Support.primaryKeyName(tableName);
    }

    /** Handles commit errors cleanly after an aborted transaction. */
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

    /** Supports fractional seconds up to microsecond precision. */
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

    @Override
    public boolean supportsCreateIfNotExists(Class<? extends DatabaseObject> type) {
        return type.isAssignableFrom(Table.class);
    }
}
