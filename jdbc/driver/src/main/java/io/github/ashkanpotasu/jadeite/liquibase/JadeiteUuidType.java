package io.github.ashkanpotasu.jadeite.liquibase;

import liquibase.database.Database;
import liquibase.datatype.DataTypeInfo;
import liquibase.datatype.DatabaseDataType;
import liquibase.datatype.LiquibaseDataType;
import liquibase.datatype.core.UUIDType;

/** {@code UUID} w Jadeite to typ {@code uuid} (Liquibase daje go tylko wybranym bazom, innym {@code char(36)}). */
@DataTypeInfo(name = "uuid", aliases = {"uniqueidentifier", "java.util.UUID"}, minParameters = 0, maxParameters = 0,
        priority = LiquibaseDataType.PRIORITY_DATABASE)
public class JadeiteUuidType extends UUIDType {
    @Override
    public boolean supports(Database database) {
        return database instanceof JadeiteDatabase;
    }

    @Override
    public DatabaseDataType toDatabaseDataType(Database database) {
        return new DatabaseDataType("UUID");
    }
}
