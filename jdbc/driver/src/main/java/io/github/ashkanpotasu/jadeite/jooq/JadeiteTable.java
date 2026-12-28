package io.github.ashkanpotasu.jadeite.jooq;

import java.sql.ResultSet;
import java.sql.SQLException;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;

import org.jooq.Record;
import org.jooq.TableOptions.TableType;
import org.jooq.impl.DSL;
import org.jooq.meta.AbstractTableDefinition;
import org.jooq.meta.ColumnDefinition;
import org.jooq.meta.DataTypeDefinition;
import org.jooq.meta.DefaultColumnDefinition;
import org.jooq.meta.DefaultDataTypeDefinition;
import org.jooq.meta.SchemaDefinition;

/** Tabela albo widok dla generatora jOOQ. */
final class JadeiteTable extends AbstractTableDefinition {
    JadeiteTable(SchemaDefinition schema, String name, String comment, TableType type, String source) {
        super(schema, name, comment, type, source);
    }

    @Override
    protected List<ColumnDefinition> getElements0() throws SQLException {
        return columns(this, getSchema(), getInputName());
    }

    /** Kolumny tabeli {@code name} jako kolumny {@code owner} (funkcja może zwracać wiersze innej tabeli). */
    @SuppressWarnings("deprecation") // konstruktor z `boolean identity` jest jedynym wspólnym dla jOOQ 3.19–3.21
    static List<ColumnDefinition> columns(AbstractTableDefinition owner, SchemaDefinition schema, String name) throws SQLException {
        JadeiteDatabase db = (JadeiteDatabase) owner.getDatabase();
        Map<String, Record> described = new HashMap<>();
        db.create().fetch("SELECT * FROM information_schema.columns WHERE table_schema = ? AND table_name = ?", schema.getInputName(), name)
                .forEach(r -> described.put(r.get("column_name", String.class), r));
        List<ColumnDefinition> out = new ArrayList<>();
        // komentarze i kolumny widoków zmaterializowanych (jak w PostgreSQL nie ma ich w `information_schema`) dają tylko metadane JDBC
        try (ResultSet rs = db.metaData().getColumns(null, JadeiteDatabase.exactly(schema.getInputName()), JadeiteDatabase.exactly(name), "%")) {
            while (rs.next()) {
                String column = rs.getString("COLUMN_NAME");
                Record r = described.get(column);
                boolean identity = "YES".equals(rs.getString("IS_AUTOINCREMENT"));
                DataTypeDefinition type;
                if (r == null) {
                    type = materialized(db, schema, rs);
                } else {
                    type = JadeiteDatabase.stored(db.type(r, "YES".equals(r.get("is_nullable")), identity ? null : r.get("column_default", String.class)),
                            r.get("generation_expression", String.class));
                }
                out.add(new DefaultColumnDefinition(owner, column, rs.getInt("ORDINAL_POSITION"), type, identity, rs.getString("REMARKS")));
            }
        }
        return out;
    }

    private static DataTypeDefinition materialized(JadeiteDatabase db, SchemaDefinition schema, ResultSet rs) throws SQLException {
        String name = rs.getString("TYPE_NAME");
        boolean array = rs.getInt("DATA_TYPE") == java.sql.Types.ARRAY;
        String element = array ? name.substring(1) : name;
        String typeSchema = typeSchema(db, schema, element);
        int size = rs.getInt("COLUMN_SIZE");
        boolean sized = size != Integer.MAX_VALUE && !array;
        boolean moment = switch (name) {
            case "time", "timetz", "timestamp", "timestamptz", "interval" -> true;
            default -> false;
        };
        Integer digits = sized ? (Integer) rs.getInt("DECIMAL_DIGITS") : null;
        String binding = !array ? db.bindingFor(typeSchema, element) : null;
        return new DefaultDataTypeDefinition(db, db.getSchema(typeSchema), array ? element + " ARRAY" : name, sized && !moment ? (Integer) size : null,
                moment ? digits : sized ? (Integer) size : null, moment ? null : digits, true, (String) null, DSL.name(typeSchema, element),
                null, binding, binding == null ? null : String.class.getName());
    }

    /** Schemat typu, którego metadane nie podają: najpierw schemat widoku, potem pozostałe, na końcu typ wbudowany. */
    private static String typeSchema(JadeiteDatabase db, SchemaDefinition schema, String type) {
        List<SchemaDefinition> schemas = new ArrayList<>(List.of(schema));
        schemas.addAll(db.getSchemata());
        for (SchemaDefinition s : schemas) {
            if (db.getEnum(s, type) != null || db.getDomain(s, type) != null) {
                return s.getInputName();
            }
        }
        String untyped = db.untypedSchema(type);
        if (untyped != null) {
            return untyped;
        }
        return switch (type) {
            case "vector", "halfvec", "sparsevec" -> "public"; // jak rozszerzenie pgvector
            default -> "pg_catalog";
        };
    }
}
