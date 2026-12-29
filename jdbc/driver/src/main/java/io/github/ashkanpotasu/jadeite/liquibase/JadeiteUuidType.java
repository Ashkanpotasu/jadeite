package io.github.ashkanpotasu.jadeite.liquibase;

import liquibase.database.Database;
import liquibase.datatype.DataTypeInfo;
import liquibase.datatype.DatabaseDataType;
import liquibase.datatype.LiquibaseDataType;
import liquibase.datatype.core.UUIDType;

/** Maps Liquibase {@code UUID} to the native {@code UUID} column type. */
@DataTypeInfo(name = "uuid", aliases = {"uniqueidentifier", "java.util.UUID"}, minParameters = 0, maxParameters = 0,
        priority = LiquibaseDataType.PRIORITY_DATABASE)
public final class JadeiteUuidType extends UUIDType {
    @Override
    public boolean supports(Database database) {
        return Support.isJadeite(database);
    }

    @Override
    public DatabaseDataType toDatabaseDataType(Database database) {
        return new DatabaseDataType("UUID");
    }
}
