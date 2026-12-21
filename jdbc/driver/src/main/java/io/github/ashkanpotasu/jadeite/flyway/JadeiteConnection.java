package io.github.ashkanpotasu.jadeite.flyway;

import java.sql.SQLException;
import org.flywaydb.core.internal.database.base.Connection;
import org.flywaydb.core.internal.database.base.Schema;
import org.flywaydb.core.internal.exception.FlywaySqlException;

/** Połączenie Flyway z obsługą wielu schematów przez {@code search_path}. */
final class JadeiteConnection extends Connection<JadeiteDatabase> {
    JadeiteConnection(JadeiteDatabase database, java.sql.Connection connection) {
        super(database, connection);
    }

    @Override
    protected String getCurrentSchemaNameOrSearchPath() throws SQLException {
        return jdbcTemplate.queryForString("SHOW search_path");
    }

    @Override
    protected Schema<?, ?> doGetCurrentSchema() throws SQLException {
        String current = jdbcTemplate.queryForString("SELECT current_schema()");
        return getSchema(current != null ? current : "public");
    }

    @Override
    @SuppressWarnings("rawtypes") // tak jest w klasie bazowej Flyway
    public void changeCurrentSchemaTo(Schema schema) {
        try {
            if (!schema.exists()) {
                return;
            }
            doChangeCurrentSchemaOrSearchPathTo(schema.toString());
        } catch (SQLException e) {
            throw new FlywaySqlException("Error setting current schema to " + schema, e);
        }
    }

    @Override
    protected void doChangeCurrentSchemaOrSearchPathTo(String schema) throws SQLException {
        if (schema == null || schema.isEmpty()) {
            jdbcTemplate.execute("SET search_path = DEFAULT");
            return;
        }
        jdbcTemplate.execute("SET search_path = " + schema);
    }

    @Override
    public Schema<?, ?> getSchema(String name) {
        return new JadeiteSchema(jdbcTemplate, database, name);
    }
}
