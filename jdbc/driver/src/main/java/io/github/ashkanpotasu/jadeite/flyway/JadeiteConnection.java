package io.github.ashkanpotasu.jadeite.flyway;

import org.flywaydb.core.internal.database.base.Connection;
import org.flywaydb.core.internal.database.base.Schema;

/** Połączenie Flyway; schemat jest jeden – {@code public}. */
final class JadeiteConnection extends Connection<JadeiteDatabase> {
    JadeiteConnection(JadeiteDatabase database, java.sql.Connection connection) {
        super(database, connection);
    }

    @Override
    protected String getCurrentSchemaNameOrSearchPath() {
        return "public";
    }

    @Override
    protected void doChangeCurrentSchemaOrSearchPathTo(String schema) {
        // jedyny schemat jest zawsze bieżący
    }

    @Override
    public Schema<?, ?> getSchema(String name) {
        return new JadeiteSchema(jdbcTemplate, database, name);
    }
}
