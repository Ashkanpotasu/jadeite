package io.github.ashkanpotasu.jadeite.liquibase;

import liquibase.change.core.LoadDataChange;
import liquibase.database.Database;
import liquibase.datatype.DataTypeInfo;
import liquibase.datatype.DatabaseDataType;
import liquibase.datatype.LiquibaseDataType;

/**
 * Formats {@code INTERVAL [fields] [(precision)]} without duplicating the precision qualifier.
 */
@DataTypeInfo(name = "interval", minParameters = 0, maxParameters = 1, priority = LiquibaseDataType.PRIORITY_DATABASE)
public final class JadeiteIntervalType extends LiquibaseDataType {
    @Override
    public boolean supports(Database database) {
        return Support.isJadeite(database);
    }

    /** Keeps {@code loadData} handling as {@link LoadDataChange.LOAD_DATA_TYPE#UNKNOWN}. */
    @Override
    public LoadDataChange.LOAD_DATA_TYPE getLoadTypeName() {
        return LoadDataChange.LOAD_DATA_TYPE.UNKNOWN;
    }

    @Override
    public DatabaseDataType toDatabaseDataType(Database database) {
        StringBuilder type = new StringBuilder("INTERVAL");
        String fields = getAdditionalInformation();
        if (fields != null && !fields.isBlank()) {
            type.append(' ').append(fields.strip().toUpperCase(java.util.Locale.ROOT));
        }
        Object[] params = getParameters();
        if (params.length > 0) {
            type.append('(').append(params[0]).append(')');
        }
        return new DatabaseDataType(type.toString());
    }
}
