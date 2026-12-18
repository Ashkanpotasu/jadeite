package io.github.ashkanpotasu.jadeite.liquibase;

import liquibase.database.Database;
import liquibase.snapshot.SnapshotGenerator;
import liquibase.snapshot.jvm.SequenceSnapshotGenerator;
import liquibase.statement.SqlStatement;
import liquibase.statement.core.RawParameterizedSqlStatement;
import liquibase.structure.DatabaseObject;
import liquibase.structure.core.Schema;

/**
 * Odczyt sekwencji z {@code information_schema.sequences} (Liquibase dla PostgreSQL czyta {@code pg_class}
 * i {@code pg_sequence}, a dla innych baz z rodziny nie umie wcale). Jak w PostgreSQL, sekwencje kolumn
 * {@code IDENTITY} są tam ukryte.
 */
// API generatorów Liquibase używa surowych typów (Class[], snapshot bez parametru), stąd ostrzeżenia bez naszej winy
@SuppressWarnings({"unchecked", "rawtypes"})
public class JadeiteSequenceSnapshotGenerator extends SequenceSnapshotGenerator {
    private static final String SQL = "SELECT sequence_name AS \"SEQUENCE_NAME\", start_value AS \"START_VALUE\", "
            + "minimum_value AS \"MIN_VALUE\", maximum_value AS \"MAX_VALUE\", increment AS \"INCREMENT_BY\", "
            + "cycle_option = 'YES' AS \"WILL_CYCLE\", data_type AS \"SEQ_TYPE\" "
            + "FROM information_schema.sequences WHERE sequence_schema = ?";

    @Override
    public int getPriority(Class<? extends DatabaseObject> objectType, Database database) {
        return Support.isJadeite(database) ? super.getPriority(objectType, database) + PRIORITY_DATABASE
                : PRIORITY_NONE;
    }

    @Override
    public Class<? extends SnapshotGenerator>[] replaces() {
        return new Class[] {SequenceSnapshotGenerator.class};
    }

    @Override
    protected SqlStatement getSelectSequenceStatement(Schema schema, Database database) {
        return new RawParameterizedSqlStatement(SQL, name(schema, database));
    }

    /** To samo dla starszych Liquibase 4 (np. 4.9 ze Spring Boot 2.7), gdzie zapytanie jest tekstem; w nowych jej nie ma. */
    protected String getSelectSequenceSql(Schema schema, Database database) {
        return SQL.replace("?", "'" + name(schema, database).replace("'", "''") + "'");
    }

    private static String name(Schema schema, Database database) {
        return schema.getName() != null ? schema.getName() : database.getDefaultSchemaName();
    }
}
