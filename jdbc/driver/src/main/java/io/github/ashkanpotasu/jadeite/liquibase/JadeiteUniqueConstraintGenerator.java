package io.github.ashkanpotasu.jadeite.liquibase;

import liquibase.database.Database;
import liquibase.database.core.PostgresDatabase;
import liquibase.sql.Sql;
import liquibase.sql.UnparsedSql;
import liquibase.sqlgenerator.SqlGenerator;
import liquibase.sqlgenerator.SqlGeneratorChain;
import liquibase.sqlgenerator.core.AddUniqueConstraintGenerator;
import liquibase.statement.core.AddUniqueConstraintStatement;

/**
 * Emits {@code DEFERRABLE} clauses on unique constraints for Liquibase 5 {@link JadeiteDatabase} instances.
 */
public final class JadeiteUniqueConstraintGenerator extends AddUniqueConstraintGenerator {
    @Override
    public int getPriority() {
        return SqlGenerator.PRIORITY_DATABASE;
    }

    @Override
    public boolean supports(AddUniqueConstraintStatement statement, Database database) {
        return Support.isJadeite(database) && !(database instanceof PostgresDatabase);
    }

    @Override
    public Sql[] generateSql(AddUniqueConstraintStatement statement, Database database,
                             SqlGeneratorChain<AddUniqueConstraintStatement> chain) {
        Sql[] sql = super.generateSql(statement, database, chain);
        String late = (statement.isDeferrable() ? " DEFERRABLE" : "") + (statement.isInitiallyDeferred() ? " INITIALLY DEFERRED" : "");
        if (sql.length != 1 || late.isEmpty()) {
            return sql;
        }
        return new Sql[] {new UnparsedSql(sql[0].toSql() + late, getAffectedUniqueConstraint(statement))};
    }
}
