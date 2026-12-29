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
 * {@code columnExists} precondition backed by {@code information_schema.columns}.
 * Replaces the built-in PostgreSQL-family precondition (registered by {@link JadeiteDatabase}).
 */
public final class JadeiteColumnExistsPrecondition extends ColumnExistsPrecondition {
    private static final String SQL = "SELECT 1 FROM information_schema.columns WHERE lower(table_schema) = lower(?) "
            + "AND lower(table_name) = lower(?) AND lower(column_name) = lower(?)";

    @Override
    public void check(Database database, DatabaseChangeLog changeLog, ChangeSet changeSet,
            ChangeExecListener changeExecListener) throws PreconditionFailedException, PreconditionErrorException {
        if (!Support.isJadeite(database) || !(database.getConnection() instanceof JdbcConnection connection)) {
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
