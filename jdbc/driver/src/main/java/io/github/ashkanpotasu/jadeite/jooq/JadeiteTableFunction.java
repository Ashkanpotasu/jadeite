package io.github.ashkanpotasu.jadeite.jooq;

import java.sql.SQLException;
import java.util.ArrayList;
import java.util.List;

import org.jooq.Record;
import org.jooq.TableOptions.TableType;
import org.jooq.meta.AbstractTableDefinition;
import org.jooq.meta.ColumnDefinition;
import org.jooq.meta.DefaultColumnDefinition;
import org.jooq.meta.ParameterDefinition;
import org.jooq.meta.SchemaDefinition;

/** Funkcja, której wynik ma kilka kolumn: w jOOQ tabela z parametrami. */
final class JadeiteTableFunction extends AbstractTableDefinition {
    private final JadeiteRoutine routine;
    private final SchemaDefinition rowSchema;
    private final String rowTable;

    JadeiteTableFunction(SchemaDefinition schema, Record r) {
        super(schema, r.get("routine_name", String.class), null, TableType.FUNCTION, null);
        this.routine = new JadeiteRoutine((JadeiteDatabase) getDatabase(), r);
        boolean table = r.get("row_type", boolean.class); // RETURNS SETOF tabela
        this.rowSchema = table ? getDatabase().getSchema(r.get("udt_schema", String.class)) : null;
        this.rowTable = r.get("udt_name", String.class);
    }

    @Override
    @SuppressWarnings("deprecation") // jak w JadeiteTable
    protected List<ColumnDefinition> getElements0() throws SQLException {
        if (rowSchema != null) {
            return JadeiteTable.columns(this, rowSchema, rowTable);
        }
        List<ColumnDefinition> out = new ArrayList<>();
        for (ParameterDefinition p : routine.getOutParameters()) {
            out.add(new DefaultColumnDefinition(this, p.getInputName(), out.size() + 1, p.getType(), false, null));
        }
        return out;
    }

    @Override
    protected List<ParameterDefinition> getParameters0() {
        return routine.getInParameters();
    }
}
