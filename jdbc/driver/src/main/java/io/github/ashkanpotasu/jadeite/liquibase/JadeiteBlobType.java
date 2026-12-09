package io.github.ashkanpotasu.jadeite.liquibase;

import liquibase.database.Database;
import liquibase.datatype.DataTypeInfo;
import liquibase.datatype.DatabaseDataType;
import liquibase.datatype.LiquibaseDataType;
import liquibase.datatype.core.BlobType;

/**
 * {@code BLOB} (i jego odpowiedniki) w Jadeite to {@code bytea}. Dla PostgreSQL Liquibase wybiera {@code oid}
 * („duży obiekt” z osobnego magazynu PostgreSQL), którego Jadeite nie ma – tak samo {@code @Lob byte[]} w
 * {@code JadeiteDialect} to {@code bytea}. Aliasy jak w {@link BlobType}.
 */
@DataTypeInfo(name = "blob", aliases = {"longblob", "longvarbinary", "java.sql.Types.BLOB", "java.sql.Types.LONGBLOB",
        "java.sql.Types.LONGVARBINARY", "java.sql.Types.VARBINARY", "java.sql.Types.BINARY", "varbinary", "binary", "image",
        "tinyblob", "mediumblob", "long binary", "long varbinary"},
        minParameters = 0, maxParameters = 1, priority = LiquibaseDataType.PRIORITY_DATABASE)
public class JadeiteBlobType extends BlobType {
    @Override
    public boolean supports(Database database) {
        return database instanceof JadeiteDatabase;
    }

    @Override
    public DatabaseDataType toDatabaseDataType(Database database) {
        return new DatabaseDataType("BYTEA");
    }
}
