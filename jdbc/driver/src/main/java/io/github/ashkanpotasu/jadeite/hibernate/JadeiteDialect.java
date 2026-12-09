package io.github.ashkanpotasu.jadeite.hibernate;

import org.hibernate.boot.model.TypeContributions;
import org.hibernate.dialect.DatabaseVersion;
import org.hibernate.dialect.PostgreSQLDialect;
import org.hibernate.dialect.type.H2DurationIntervalSecondJdbcType;
import org.hibernate.engine.jdbc.dialect.spi.DialectResolutionInfo;
import org.hibernate.service.ServiceRegistry;
import org.hibernate.type.SqlTypes;
import org.hibernate.type.descriptor.jdbc.BlobJdbcType;
import org.hibernate.type.descriptor.jdbc.ClobJdbcType;
import org.hibernate.type.descriptor.jdbc.NClobJdbcType;
import org.hibernate.type.descriptor.jdbc.spi.JdbcTypeRegistry;

/**
 * Dialekt Hibernate (7+) dla Jadeite. SQL Jadeite to dialekt PostgreSQL, więc to {@link PostgreSQLDialect}
 * z poprawkami tam, gdzie Jadeite czegoś jeszcze nie ma. Hibernate wybiera go sam ({@link JadeiteDialectResolver});
 * ustawiać {@code hibernate.dialect} nie trzeba.
 *
 * <p>Jedyna różnica wobec PostgreSQL widoczna w schemacie tworzonym przez Hibernate: {@code @Lob} to
 * {@code text}/{@code bytea} (PostgreSQL: {@code oid} i duże obiekty, których Jadeite nie ma).
 */
public class JadeiteDialect extends PostgreSQLDialect {
    /** Wersja PostgreSQL, której składnię naśladujemy (od niej zależą funkcje, które Hibernate włącza). */
    static final DatabaseVersion POSTGRES = DatabaseVersion.make(16);

    public JadeiteDialect() {
        super(POSTGRES);
    }

    /** Dla Hibernate: wersja Jadeite z połączenia nie jest wersją PostgreSQL, więc jej nie używamy. */
    public JadeiteDialect(DialectResolutionInfo info) {
        this();
    }

    @Override
    protected String columnType(int sqlTypeCode) {
        return switch (sqlTypeCode) {
            case SqlTypes.BLOB -> "bytea";
            case SqlTypes.CLOB, SqlTypes.NCLOB -> "text";
            default -> super.columnType(sqlTypeCode);
        };
    }

    @Override
    protected String castType(int sqlTypeCode) {
        return switch (sqlTypeCode) {
            case SqlTypes.BLOB -> "bytea";
            case SqlTypes.CLOB, SqlTypes.NCLOB -> "text";
            default -> super.castType(sqlTypeCode);
        };
    }

    /**
     * Duże wartości idą jak zwykłe: {@code setBytes}/{@code getBytes}, {@code setString}/{@code getString}.
     * {@code Duration} (kolumna {@code interval second(6)}, jak w PostgreSQL) przez {@code setObject(Duration)}
     * i {@code getObject(.., Duration.class)} – bez klasy {@code PGInterval} sterownika PostgreSQL. Typ Hibernate nazywa się
     * „H2”, bo H2 wiąże interwały tak samo; z H2 nie ma nic wspólnego poza tym.
     */
    @Override
    public void contributeTypes(TypeContributions typeContributions, ServiceRegistry serviceRegistry) {
        super.contributeTypes(typeContributions, serviceRegistry);
        JdbcTypeRegistry registry = typeContributions.getTypeConfiguration().getJdbcTypeRegistry();
        registry.addDescriptor(SqlTypes.BLOB, BlobJdbcType.MATERIALIZED);
        registry.addDescriptor(SqlTypes.CLOB, ClobJdbcType.MATERIALIZED);
        registry.addDescriptor(SqlTypes.NCLOB, NClobJdbcType.MATERIALIZED);
        registry.addDescriptor(SqlTypes.INTERVAL_SECOND, H2DurationIntervalSecondJdbcType.INSTANCE);
    }

    /**
     * PostgreSQL wycisza tu komunikaty „table does not exist, skipping” przed {@code DROP ... IF EXISTS}; Jadeite ich nie
     * wysyła i nie ma {@code SET}.
     */
    @Override
    public String getBeforeDropStatement() {
        return null;
    }
}
