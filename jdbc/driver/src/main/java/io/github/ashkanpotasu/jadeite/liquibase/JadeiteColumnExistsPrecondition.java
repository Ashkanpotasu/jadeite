package io.github.ashkanpotasu.jadeite.liquibase;

import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.SQLException;

import liquibase.changelog.ChangeSet;
import liquibase.changelog.DatabaseChangeLog;
import liquibase.changelog.visitor.ChangeExecListener;
import liquibase.database.Database;
import liquibase.database.jvm.JdbcConnection;
import liquibase.exception.DatabaseException;
import liquibase.exception.PreconditionErrorException;
import liquibase.exception.PreconditionFailedException;
import liquibase.precondition.core.ColumnExistsPrecondition;

/**
 * Warunek {@code columnExists} sprawdzany przez {@code information_schema.columns}.
 *
 * <p>Liquibase dla całej rodziny PostgreSQL pyta o kolumnę wprost w {@code pg_attribute} i {@code pg_class} (wnętrze
 * PostgreSQL, którego Jadeite nie ma). Ten warunek zastępuje wbudowany pod tą samą nazwą (rejestruje go
 * {@link JadeiteDatabase}); dla każdej innej bazy działa dokładnie jak oryginał. Zapytanie o nieistniejącą kolumnę
 * („{@code select kolumna from tabela}”, jak dla innych baz) odpada: błąd przerwałby transakcję Liquibase (25P02).
 */
public class JadeiteColumnExistsPrecondition extends ColumnExistsPrecondition {
    private static final String SQL = "SELECT 1 FROM information_schema.columns WHERE table_schema = lower(?) "
            + "AND lower(table_name) = lower(?) AND lower(column_name) = lower(?)";

    @Override
    public void check(Database database, DatabaseChangeLog changeLog, ChangeSet changeSet,
            ChangeExecListener changeExecListener) throws PreconditionFailedException, PreconditionErrorException {
        if (!(database instanceof JadeiteDatabase) || !(database.getConnection() instanceof JdbcConnection connection)) {
            super.check(database, changeLog, changeSet, changeExecListener);
            return;
        }
        String schema = getSchemaName() != null ? getSchemaName() : database.getDefaultSchemaName();
        try (PreparedStatement statement = connection.prepareStatement(SQL)) {
            statement.setString(1, schema);
            statement.setString(2, getTableName());
            statement.setString(3, getColumnName());
            try (ResultSet rows = statement.executeQuery()) {
                if (!rows.next()) {
                    throw new PreconditionFailedException(String.format("Column %s.%s.%s does not exist", schema,
                            getTableName(), getColumnName()), changeLog, this);
                }
            }
        } catch (SQLException | DatabaseException e) {
            throw new PreconditionErrorException(e, changeLog, this);
        }
    }
}
