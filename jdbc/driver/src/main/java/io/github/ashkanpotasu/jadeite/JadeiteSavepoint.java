package io.github.ashkanpotasu.jadeite;

import java.sql.SQLException;
import java.sql.Savepoint;

/**
 * Savepoint z {@link JadeiteConnection#setSavepoint()}: bez nazwy ma numer, z nazwą – nazwę (jak wymaga JDBC). W bazie
 * to zwykły {@code SAVEPOINT "nazwa"}; savepoint bez nazwy dostaje nazwę {@code jdbc_savepoint_<numer>}, jak w pgjdbc.
 */
final class JadeiteSavepoint implements Savepoint {
    private final int id;
    private final String name;
    boolean released;

    JadeiteSavepoint(int id, String name) {
        this.id = id;
        this.name = name;
    }

    @Override
    public int getSavepointId() throws SQLException {
        if (name != null) {
            throw new SQLException("a named savepoint has no id", "3B001");
        }
        return id;
    }

    @Override
    public String getSavepointName() throws SQLException {
        if (name == null) {
            throw new SQLException("an unnamed savepoint has no name", "3B001");
        }
        return name;
    }

    /** Nazwa w SQL: identyfikator w cudzysłowie (wielkość liter i znaki bez zmian). */
    String sqlName() {
        String n = name != null ? name : "jdbc_savepoint_" + id;
        return '"' + n.replace("\"", "\"\"") + '"';
    }

    @Override
    public String toString() {
        return name != null ? name : "jdbc_savepoint_" + id;
    }
}
