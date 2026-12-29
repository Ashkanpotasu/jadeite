package io.github.ashkanpotasu.jadeite.liquibase;

import liquibase.database.Database;
import liquibase.database.core.PostgresDatabase;
import liquibase.sqlgenerator.SqlGenerator;
import liquibase.sqlgenerator.core.SetTableRemarksGenerator;
import liquibase.statement.core.SetTableRemarksStatement;

/**
 * Enables {@code COMMENT ON TABLE} generation for Liquibase 5 {@link JadeiteDatabase} instances.
 */
public final class JadeiteTableRemarksGenerator extends SetTableRemarksGenerator {
    @Override
    public int getPriority() {
        return SqlGenerator.PRIORITY_DATABASE;
    }

    @Override
    public boolean supports(SetTableRemarksStatement statement, Database database) {
        return Support.isJadeite(database) && !(database instanceof PostgresDatabase);
    }
}
