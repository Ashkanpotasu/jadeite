package io.github.ashkanpotasu.jadeite.liquibase;

import liquibase.database.Database;
import liquibase.database.core.PostgresDatabase;
import liquibase.sqlgenerator.SqlGenerator;
import liquibase.sqlgenerator.core.SetTableRemarksGenerator;
import liquibase.statement.core.SetTableRemarksStatement;

/**
 * {@code COMMENT ON TABLE} ({@code setTableRemarks} i {@code remarks} w {@code createTable}): Liquibase 5 zna je tylko dla klasy
 * {@link PostgresDatabase}, choć komentarze kolumn i widoków dla całej rodziny PostgreSQL. W {@code createTable} pominąłby
 * komentarz bez ostrzeżenia. W Liquibase 4 nasza baza jest podklasą {@code PostgresDatabase}, więc tam wystarcza oryginał.
 */
public class JadeiteTableRemarksGenerator extends SetTableRemarksGenerator {
    @Override
    public int getPriority() {
        return SqlGenerator.PRIORITY_DATABASE;
    }

    @Override
    public boolean supports(SetTableRemarksStatement statement, Database database) {
        return Support.isJadeite(database) && !(database instanceof PostgresDatabase);
    }
}
