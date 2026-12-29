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

/**
 * Hibernate ORM 6.6/7 dialect for Jadeite (for Hibernate 5.6 see {@code JadeiteHibernate5Dialect}).
 * Discovered automatically via {@link JadeiteDialectResolver}.
 *
 * <p>Extends {@link PostgreSQLDialect} and maps {@code @Lob} columns to {@code text}/{@code bytea}
 * instead of PostgreSQL {@code oid} large objects.
 */
public class JadeiteDialect extends PostgreSQLDialect {
    /** Target PostgreSQL compatibility version exposed to Hibernate. */
    static final DatabaseVersion POSTGRES = DatabaseVersion.make(16);

    /** Creates a new {@code JadeiteDialect}. */
    public JadeiteDialect() {
        super(POSTGRES);
    }

    /**
     * Creates a new {@code JadeiteDialect} ignoring the Jadeite version reported in {@code info}.
     *
     * @param info resolution metadata supplied by Hibernate
     */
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
     * Registers materialized LOB JDBC types and duration mapping for {@code interval second(6)}.
     */
    @Override
    public void contributeTypes(TypeContributions typeContributions, ServiceRegistry serviceRegistry) {
        super.contributeTypes(typeContributions, serviceRegistry);
        JdbcTypeRegistry registry = typeContributions.getTypeConfiguration().getJdbcTypeRegistry();
        registry.addDescriptor(SqlTypes.BLOB, BlobJdbcType.MATERIALIZED);
        registry.addDescriptor(SqlTypes.CLOB, ClobJdbcType.MATERIALIZED);
        registry.addDescriptor(SqlTypes.NCLOB, NClobJdbcType.MATERIALIZED);
        registry.addDescriptor(SqlTypes.INTERVAL_SECOND, DurationJdbcType.INSTANCE);
    }

    /**
     * Emits only {@code create type ... as enum (...)} without unsupported {@code CREATE CAST ... WITH INOUT} statements.
     */
    @Override
    public String[] getCreateEnumTypeCommand(String name, String[] values) {
        return new String[] { super.getCreateEnumTypeCommand(name, values)[0] };
    }

    /**
     * Returns {@code null} because Jadeite does not emit redundant notices before {@code DROP ... IF EXISTS}.
     */
    @Override
    public String getBeforeDropStatement() {
        return null;
    }
}
