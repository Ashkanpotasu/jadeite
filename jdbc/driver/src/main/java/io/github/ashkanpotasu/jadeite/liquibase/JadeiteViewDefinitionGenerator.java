package io.github.ashkanpotasu.jadeite.liquibase;

import liquibase.CatalogAndSchema;
import liquibase.database.Database;
import liquibase.sql.Sql;
import liquibase.sql.UnparsedSql;
import liquibase.sqlgenerator.SqlGeneratorChain;
import liquibase.sqlgenerator.core.GetViewDefinitionGenerator;
import liquibase.statement.core.GetViewDefinitionStatement;

/**
 * Reads view definitions from {@code information_schema.views} for Jadeite databases.
 */
public final class JadeiteViewDefinitionGenerator extends GetViewDefinitionGenerator {
    @Override
    public int getPriority() {
        return PRIORITY_DATABASE + 5; // przed GetViewDefinitionGeneratorPostgres
    }

    @Override
    public boolean supports(GetViewDefinitionStatement statement, Database database) {
        return Support.isJadeite(database);
    }

    @Override
    @SuppressWarnings("rawtypes") // nadklasa Liquibase deklaruje łańcuch bez typu
    public Sql[] generateSql(GetViewDefinitionStatement statement, Database database, SqlGeneratorChain sqlGeneratorChain) {
        CatalogAndSchema schema = new CatalogAndSchema(statement.getCatalogName(), statement.getSchemaName()).customize(database);
        String schemaName = schema.getSchemaName() == null ? "public" : schema.getSchemaName();
        return new Sql[] {new UnparsedSql("SELECT view_definition FROM information_schema.views WHERE table_schema = '"
                + quote(schemaName) + "' AND table_name = '" + quote(statement.getViewName()) + "'")};
    }

    private static String quote(String s) {
        return s.replace("'", "''");
    }
}
