package io.github.ashkanpotasu.jadeite.liquibase;

import liquibase.database.Database;
import liquibase.sqlgenerator.core.CreateIndexGeneratorPostgres;
import liquibase.statement.core.CreateIndexStatement;

/**
 * {@code CREATE INDEX} jak dla PostgreSQL: nazwa indeksu bez schematu ({@code CREATE INDEX i ON public.t}). Ogólny
 * generator Liquibase dopisuje schemat do nazwy ({@code public.i}), czego PostgreSQL – i Jadeite – nie przyjmuje.
 */
public class JadeiteCreateIndexGenerator extends CreateIndexGeneratorPostgres {
    @Override
    public boolean supports(CreateIndexStatement statement, Database database) {
        return database instanceof JadeiteDatabase;
    }
}
