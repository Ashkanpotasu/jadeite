package io.github.ashkanpotasu.jadeite.hibernate;

import org.hibernate.boot.model.TypeContributions;
import org.hibernate.dialect.DatabaseVersion;
import org.hibernate.dialect.PostgreSQLDialect;
import org.hibernate.engine.jdbc.dialect.spi.DialectResolutionInfo;
import org.hibernate.service.ServiceRegistry;
import org.hibernate.type.SqlTypes;
import org.hibernate.type.descriptor.jdbc.BlobJdbcType;
import org.hibernate.type.descriptor.jdbc.ClobJdbcType;
import org.hibernate.type.descriptor.jdbc.NClobJdbcType;
import org.hibernate.type.descriptor.jdbc.spi.JdbcTypeRegistry;
import org.hibernate.type.descriptor.sql.internal.DdlTypeImpl;

/**
 * Dialekt Hibernate (7+) dla Jadeite. SQL Jadeite to dialekt PostgreSQL, więc to {@link PostgreSQLDialect}
 * z poprawkami tam, gdzie Jadeite czegoś jeszcze nie ma. Hibernate wybiera go sam ({@link JadeiteDialectResolver});
 * ustawiać {@code hibernate.dialect} nie trzeba.
 *
 * <p>Różnice wobec PostgreSQL widoczne w schemacie tworzonym przez Hibernate:
 * <ul>
 *   <li>{@code @Lob} to {@code text}/{@code bytea} (PostgreSQL: {@code oid} i duże obiekty, których Jadeite nie ma);
 *   <li>{@code Float} to {@code float(53)} (brak typu {@code real}), {@code char}/{@code Character} to {@code varchar(n)}
 *       (brak typu {@code char(n)}).
 * </ul>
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
            case SqlTypes.FLOAT, SqlTypes.REAL -> "float(53)";
            case SqlTypes.CHAR, SqlTypes.NCHAR -> "varchar($l)";
            default -> super.columnType(sqlTypeCode);
        };
    }

    /** PostgreSQL rejestruje {@code float} o małej precyzji jako {@code float4}, z pominięciem {@link #columnType}. */
    @Override
    protected void registerColumnTypes(TypeContributions typeContributions, ServiceRegistry serviceRegistry) {
        super.registerColumnTypes(typeContributions, serviceRegistry);
        typeContributions.getTypeConfiguration().getDdlTypeRegistry()
                .addDescriptor(new DdlTypeImpl(SqlTypes.FLOAT, "float(53)", "float8", this));
    }

    @Override
    protected String castType(int sqlTypeCode) {
        return switch (sqlTypeCode) {
            case SqlTypes.FLOAT, SqlTypes.REAL -> "float8";
            case SqlTypes.CHAR, SqlTypes.NCHAR -> "varchar";
            case SqlTypes.BLOB -> "bytea";
            case SqlTypes.CLOB, SqlTypes.NCLOB -> "text";
            default -> super.castType(sqlTypeCode);
        };
    }

    /** Duże wartości idą jak zwykłe: {@code setBytes}/{@code getBytes}, {@code setString}/{@code getString}. */
    @Override
    public void contributeTypes(TypeContributions typeContributions, ServiceRegistry serviceRegistry) {
        super.contributeTypes(typeContributions, serviceRegistry);
        JdbcTypeRegistry registry = typeContributions.getTypeConfiguration().getJdbcTypeRegistry();
        registry.addDescriptor(SqlTypes.BLOB, BlobJdbcType.MATERIALIZED);
        registry.addDescriptor(SqlTypes.CLOB, ClobJdbcType.MATERIALIZED);
        registry.addDescriptor(SqlTypes.NCLOB, NClobJdbcType.MATERIALIZED);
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
