package io.github.ashkanpotasu.jadeite.liquibase;

import liquibase.database.Database;
import liquibase.datatype.DataTypeInfo;
import liquibase.datatype.DatabaseDataType;
import liquibase.datatype.LiquibaseDataType;
import liquibase.datatype.core.BlobType;

/**
 * Maps Liquibase {@code BLOB} (and binary aliases) to {@code BYTEA} instead of PostgreSQL {@code oid} large objects.
 */
@DataTypeInfo(name = "blob", aliases = {"longblob", "longvarbinary", "java.sql.Types.BLOB", "java.sql.Types.LONGBLOB",
        "java.sql.Types.LONGVARBINARY", "java.sql.Types.VARBINARY", "java.sql.Types.BINARY", "varbinary", "binary", "image",
        "tinyblob", "mediumblob", "long binary", "long varbinary"},
        minParameters = 0, maxParameters = 1, priority = LiquibaseDataType.PRIORITY_DATABASE)
public final class JadeiteBlobType extends BlobType {
    @Override
    public boolean supports(Database database) {
        return Support.isJadeite(database);
    }

    @Override
    public DatabaseDataType toDatabaseDataType(Database database) {
        return new DatabaseDataType("BYTEA");
    }
}
