package io.github.ashkanpotasu.jadeite.liquibase;

import liquibase.database.Database;
import liquibase.sqlgenerator.core.CreateIndexGeneratorPostgres;
import liquibase.statement.core.CreateIndexStatement;

/**
 * Emits PostgreSQL-style {@code CREATE INDEX} statements without a schema prefix on the index name.
 */
public final class JadeiteCreateIndexGenerator extends CreateIndexGeneratorPostgres {
    @Override
    public boolean supports(CreateIndexStatement statement, Database database) {
        return Support.isJadeite(database);
    }
}
