package io.github.ashkanpotasu.jadeite.liquibase;

import java.nio.charset.StandardCharsets;
import java.sql.SQLException;

import liquibase.database.DatabaseConnection;
import liquibase.database.core.AbstractPostgresDatabase;
import liquibase.exception.DatabaseException;
import liquibase.precondition.PreconditionFactory;
import liquibase.structure.DatabaseObject;
import liquibase.structure.core.Table;

/**
 * Obsługa Jadeite w Liquibase, wykrywana sama (ServiceLoader, {@code META-INF/services/liquibase.database.Database}).
 *
 * <p>Podstawą jest {@link AbstractPostgresDatabase} – wspólna część rodziny PostgreSQL w Liquibase: składnia SQL
 * (cytowanie nazw, małe litery, {@code GENERATED ... AS IDENTITY}, typy), bo dialekt Jadeite jest bliski PostgreSQL.
 * Celowo <b>nie</b> {@code PostgresDatabase}: dla niej Liquibase czyta schemat z wnętrza PostgreSQL ({@code pg_class},
 * {@code pg_index}, {@code pg_sequence}), ustawia {@code search_path} i pyta o {@code pg_settings} – Jadeite tego nie ma
 * i nie udaje. Schemat czytamy standardowo: {@code DatabaseMetaData} i {@code information_schema}.
 * W changelogu: {@code dbms: jadeite}.
 */
public final class JadeiteDatabase extends AbstractPostgresDatabase {
    public static final String PRODUCT_NAME = "Jadeite";

    private static final String IN_FAILED_TRANSACTION = "25P02";

    /** Długość nazwy jak w PostgreSQL (63 bajty) – dotyczy nazw kluczy głównych tworzonych przez Liquibase. */
    private static final int MAX_NAME_BYTES = 63;

    static {
        // Zastępuje wbudowany columnExists (pytający o pg_attribute); fabryka bierze ostatnią rejestrację pod nazwą.
        // Bazy Liquibase powstają przed czytaniem changelogu, więc warunek jest na miejscu, zanim ktoś go użyje.
        PreconditionFactory.getInstance().register(new JadeiteColumnExistsPrecondition());
    }

    public JadeiteDatabase() {
        setCurrentDateTimeFunction("now()");
        sequenceNextValueFunction = "nextval('%s')";
        sequenceCurrentValueFunction = "currval('%s')";
        // typy, których Liquibase nie przerabia na „swoje” odpowiedniki
        unmodifiableDataTypes.addAll(java.util.List.of("bool", "int2", "int4", "int8", "float4", "float8", "bytea", "date",
                "timestamptz", "timetz", "text", "uuid", "json", "jsonb", "jsonpath", "bpchar"));
    }

    @Override
    public boolean isCorrectDatabaseImplementation(DatabaseConnection conn) throws DatabaseException {
        return PRODUCT_NAME.equalsIgnoreCase(conn.getDatabaseProductName());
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
        return url.startsWith("jdbc:jadeite:") ? "io.github.ashkanpotasu.jadeite.JadeiteDriver" : null;
    }

    /** Jadeite ma jeden schemat ({@code public}); domyślnie Liquibase pytałby o {@code current_schema()} przez CallableStatement. */
    @Override
    protected String getConnectionSchemaName() {
        return "public";
    }

    /** Kolumny automatyczne zawsze jako {@code IDENTITY}, nie {@code serial} (Liquibase wybiera po wersji PostgreSQL). */
    @Override
    public boolean useSerialDatatypes() {
        return false;
    }

    @Override
    protected String getAutoIncrementClause(String generationType, Boolean defaultOnNull) {
        return "GENERATED " + (generationType == null || generationType.isBlank() ? "BY DEFAULT" : generationType) + " AS IDENTITY";
    }

    /** Nazwa klucza głównego jak w PostgreSQL: {@code <tabela>_pkey}, najwyżej 63 bajty. */
    @Override
    public String generatePrimaryKeyName(String tableName) {
        String suffix = "_pkey";
        String base = tableName;
        while (base.getBytes(StandardCharsets.UTF_8).length + suffix.length() > MAX_NAME_BYTES) {
            base = base.substring(0, base.offsetByCodePoints(base.length(), -1));
        }
        return base + suffix;
    }

    /**
     * Liquibase czasem sam łapie błąd zapytania (np. sprawdza tabelę blokady, której jeszcze nie ma, w {@code updateSql})
     * i potem wywołuje {@code commit}. W PostgreSQL taki {@code COMMIT} po cichu staje się {@code ROLLBACK}, a pgjdbc nie
     * zgłasza błędu. Sterownik Jadeite zgłasza wtedy 25P02 (ciche wycofanie łatwo przeoczyć) – tu, tylko dla Liquibase,
     * zachowujemy się jak PostgreSQL. Błąd migracji przerywa Liquibase, zanim dojdzie do {@code commit}.
     */
    @Override
    public void commit() throws DatabaseException {
        try {
            super.commit();
        } catch (DatabaseException e) {
            if (!(e.getCause() instanceof SQLException sql) || !IN_FAILED_TRANSACTION.equals(sql.getSQLState())) {
                throw e;
            }
            // transakcja jest już wycofana (sterownik zrobił to przy commit)
        }
    }

    /** Ułamki sekund do mikrosekund, jak w PostgreSQL. */
    @Override
    public int getMaxFractionalDigitsForTimestamp() {
        return 6;
    }

    @Override
    public boolean supportsInitiallyDeferrableColumns() {
        return false;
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
