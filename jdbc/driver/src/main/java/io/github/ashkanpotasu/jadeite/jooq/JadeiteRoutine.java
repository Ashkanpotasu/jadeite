package io.github.ashkanpotasu.jadeite.jooq;

import org.jooq.Record;
import org.jooq.meta.DataTypeDefinition;
import org.jooq.meta.DefaultParameterDefinition;
import org.jooq.meta.InOutDefinition;
import org.jooq.meta.postgres.PostgresRoutineDefinition;

/**
 * Funkcja albo procedura dla generatora jOOQ ({@code r} = wiersz {@code JadeiteDatabase.ROUTINES}). Klasa bazowa jest z PostgreSQL, bo tylko po niej
 * generator poznaje procedurę (wywoływaną przez {@code CALL}); sama niczego z {@code pg_catalog} nie czyta, a parametry i typ wyniku podajemy tu.
 */
final class JadeiteRoutine extends PostgresRoutineDefinition {
    private final String specificName;

    JadeiteRoutine(JadeiteDatabase db, Record r) {
        super(db, r);
        this.specificName = r.get("specific_name", String.class);
        String type = r.get("data_type", String.class);
        // przy parametrach OUT wynikiem są one, a procedura go nie ma
        boolean result = type != null && !type.equals("void") && !hasOut(db);
        returnValue = result ? new DefaultParameterDefinition(this, "RETURN_VALUE", -1, db.type(r, null, null)) : null;
    }

    private boolean hasOut(JadeiteDatabase db) {
        return !db.create().fetch("""
                SELECT 1 FROM information_schema.parameters WHERE specific_schema = ? AND specific_name = ? AND parameter_mode <> 'IN'""",
                getSchema().getInputName(), specificName).isEmpty();
    }

    @Override
    protected void init0() {
        JadeiteDatabase db = (JadeiteDatabase) getDatabase();
        db.create().fetch("SELECT * FROM information_schema.parameters WHERE specific_schema = ? AND specific_name = ? ORDER BY ordinal_position",
                getSchema().getInputName(), specificName).forEach(r -> {
            String name = r.get("parameter_name", String.class);
            String defaultValue = r.get("parameter_default", String.class);
            DataTypeDefinition type = db.type(r, null, defaultValue);
            boolean unnamed = name == null || name.isEmpty();
            addParameter(InOutDefinition.getFromString(r.get("parameter_mode", String.class)),
                    new DefaultParameterDefinition(this, unnamed ? null : name, r.get("ordinal_position", int.class), type, defaultValue != null, unnamed));
        });
    }
}
