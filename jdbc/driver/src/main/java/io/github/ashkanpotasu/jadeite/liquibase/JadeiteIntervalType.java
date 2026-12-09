package io.github.ashkanpotasu.jadeite.liquibase;

import liquibase.change.core.LoadDataChange;
import liquibase.database.Database;
import liquibase.datatype.DataTypeInfo;
import liquibase.datatype.DatabaseDataType;
import liquibase.datatype.LiquibaseDataType;

/**
 * {@code INTERVAL [pola] [(p)]}. Liquibase nie zna tego typu i z {@code INTERVAL SECOND(6)} robi
 * {@code INTERVAL SECOND(6)(6) SECOND} (tak samo dla PostgreSQL); tu składamy go z powrotem: pola („SECOND”,
 * „DAY TO SECOND”) Liquibase podaje jako informację dodatkową, cyfry ułamka – jako parametr.
 */
@DataTypeInfo(name = "interval", minParameters = 0, maxParameters = 1, priority = LiquibaseDataType.PRIORITY_DATABASE)
public class JadeiteIntervalType extends LiquibaseDataType {
    @Override
    public boolean supports(Database database) {
        return database instanceof JadeiteDatabase;
    }

    /** {@code loadData} jak dla typu nieznanego Liquibase (tak było przed tą klasą). */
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
