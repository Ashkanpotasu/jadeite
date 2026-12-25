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
 * Obsługa Jadeite w Liquibase 5 (w 4: {@link JadeiteLiquibase4Database}), wykrywana sama (ServiceLoader,
 * {@code META-INF/services/liquibase.database.Database}).
 *
 * <p>Podstawą jest {@link AbstractPostgresDatabase} – wspólna część rodziny PostgreSQL w Liquibase: składnia SQL
 * (cytowanie nazw, małe litery, {@code GENERATED ... AS IDENTITY}, typy), bo dialekt Jadeite jest bliski PostgreSQL.
 * Celowo <b>nie</b> {@code PostgresDatabase}: dla niej Liquibase czyta schemat z wnętrza PostgreSQL ({@code pg_class},
 * {@code pg_index}, {@code pg_sequence}), ustawia {@code search_path} i pyta o {@code pg_settings} – Jadeite tego nie ma
 * i nie udaje. Schemat czytamy standardowo: {@code DatabaseMetaData} i {@code information_schema}.
 * W changelogu: {@code dbms: jadeite}.
 */
public final class JadeiteDatabase extends AbstractPostgresDatabase {
    public static final String PRODUCT_NAME = Support.PRODUCT_NAME;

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

    /** {@link CatalogQueries#withPartitioned} */
    @Override
    public void setConnection(DatabaseConnection conn) {
        boolean jdbc = conn instanceof JdbcConnection;
        super.setConnection(jdbc ? new JdbcConnection(CatalogQueries.withPartitioned(((JdbcConnection) conn).getUnderlyingConnection())) : conn);
    }

    /** {@link Support#dropPartitioned} */
    @Override
    public void dropDatabaseObjects(CatalogAndSchema schema) throws LiquibaseException {
        Support.dropPartitioned(this, schema, table -> true);
        super.dropDatabaseObjects(schema);
    }

    /** To samo z filtrem obiektów ({@code excludeObjects}). */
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

    /** Bieżący schemat z {@code current_schema()} (zwykłym zapytaniem, nie przez {@code CallableStatement}). */
    @Override
    protected String getConnectionSchemaName() {
        return Support.currentSchema(getConnection());
    }

    /** Kolumny automatyczne zawsze jako {@code IDENTITY}, nie {@code serial} (Liquibase wybiera po wersji PostgreSQL). */
    @Override
    public boolean useSerialDatatypes() {
        return false;
    }

    @Override
    protected String getAutoIncrementClause(String generationType, Boolean defaultOnNull) {
        return Support.autoIncrement(generationType);
    }

    /** Nazwa klucza głównego jak w PostgreSQL: {@code <tabela>_pkey}, najwyżej 63 bajty. */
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

    /** Ułamki sekund do mikrosekund, jak w PostgreSQL. */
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
