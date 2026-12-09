package io.github.ashkanpotasu.jadeite.flyway;

import java.sql.SQLException;
import org.flywaydb.core.internal.database.base.Table;
import org.flywaydb.core.internal.jdbc.JdbcTemplate;

/** Tabela (w praktyce: tabela historii migracji). */
final class JadeiteTable extends Table<JadeiteDatabase, JadeiteSchema> {
    JadeiteTable(JdbcTemplate jdbcTemplate, JadeiteDatabase database, JadeiteSchema schema, String name) {
        super(jdbcTemplate, database, schema, name);
    }

    @Override
    protected void doDrop() throws SQLException {
        jdbcTemplate.execute("DROP TABLE " + this);
    }

    @Override
    protected boolean doExists() throws SQLException {
        return jdbcTemplate.queryForInt("SELECT count(*) FROM information_schema.tables WHERE table_schema = ? AND table_name = ?",
                schema.getName(), name) > 0;
    }

    /**
     * Blokada do końca transakcji. Jadeite nie ma {@code FOR UPDATE}, ale ma jednego pisarza na bazę: instrukcja
     * zmieniająca dane (tu – żadnego wiersza) czyni tę transakcję pisarzem, a inny proces migracji czeka.
     */
    @Override
    protected void doLock() throws SQLException {
        jdbcTemplate.execute("UPDATE " + this + " SET \"installed_rank\" = \"installed_rank\" WHERE false");
    }
}
