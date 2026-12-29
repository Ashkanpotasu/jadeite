package io.github.ashkanpotasu.jadeite;

import java.io.InputStream;
import java.io.Reader;
import java.math.BigDecimal;
import java.net.URL;
import java.sql.Array;
import java.sql.Blob;
import java.sql.CallableStatement;
import java.sql.Clob;
import java.sql.Date;
import java.sql.NClob;
import java.sql.Ref;
import java.sql.ResultSet;
import java.sql.RowId;
import java.sql.SQLException;
import java.sql.SQLType;
import java.sql.SQLXML;
import java.sql.Time;
import java.sql.Timestamp;
import java.util.Calendar;
import java.util.List;
import java.util.Map;

/**
 * Wywołanie procedury lub funkcji ({@code {call p(?, ?)}}, {@code {? = call f(?, ?)}} oraz {@code CALL p(?, ?)})
 * z obsługą parametrów wyjściowych ({@code OUT}, {@code INOUT}) odczytywanych po indeksie i po nazwie.
 * Zwykły SQL bez zarejestrowanych parametrów {@code OUT} działa tak jak {@link JadeitePreparedStatement}.
 */
final class JadeiteCallableStatement extends JadeitePreparedStatement implements CallableStatement {
    private final boolean hasReturn;
    private final boolean[] outRegistered;
    private int[] outColumnMap;
    private JadeiteResultSet outResult;
    private CallArguments arguments;

    JadeiteCallableStatement(JadeiteConnection conn, String sql) throws SQLException {
        this(conn, SqlText.translateCall(sql));
    }

    private JadeiteCallableStatement(JadeiteConnection conn, SqlText.CallTranslation t) {
        super(conn, t.text(), t.parts(), null);
        this.hasReturn = t.hasReturn();
        this.outRegistered = new boolean[t.text().params()];
    }

    private boolean hasOutParameters() {
        if (hasReturn) {
            return true;
        }
        for (boolean r : outRegistered) {
            if (r) {
                return true;
            }
        }
        return false;
    }

    private void checkParamIndex(int parameterIndex) throws SQLException {
        checkOpen();
        if (parameterIndex < 1 || parameterIndex > params.length) {
            throw new SQLException("The column index is out of range: " + parameterIndex + ", number of columns: " + params.length + ".", "22023");
        }
    }

    /** Numer parametru o tej nazwie; nazwy z katalogu są czytane przy pierwszym użyciu. */
    private int named(String parameterName) throws SQLException {
        checkOpen();
        if (arguments == null) {
            arguments = new CallArguments(conn, sql, hasReturn);
        }
        return arguments.index(parameterName);
    }

    private int outColumn(int parameterIndex) throws SQLException {
        checkParamIndex(parameterIndex);
        if (outResult == null || outColumnMap == null) {
            throw new SQLException("CallableStatement has not been executed or has no output parameters.", "22023");
        }
        int col = outColumnMap[parameterIndex - 1];
        if (col == 0) {
            throw new SQLException("Parameter " + parameterIndex + " was not registered as an OUT parameter.", "22023");
        }
        return col;
    }

    private JadeiteResultSet requireOutResult() throws SQLException {
        checkOpen();
        if (outResult == null) {
            throw new SQLException("CallableStatement has not been executed or has no output parameters.", "22023");
        }
        return outResult;
    }

    @Override
    byte[] encode(Object[] values) throws SQLException {
        int start = hasReturn ? 1 : 0;
        Wire.Writer w = new Wire.Writer().u32(values.length - start);
        for (int i = start; i < values.length; i++) {
            if (values[i] != UNSET) {
                w.value(values[i]);
            } else if (outRegistered[i]) {
                w.value(null); // parametr tylko OUT: w CALL zajmuje pozycję jako NULL
            } else {
                throw new SQLException("No value specified for parameter " + (i + 1) + ".", "22023");
            }
        }
        return w.toArray();
    }

    @Override
    void closeResults() throws SQLException {
        super.closeResults();
        if (outResult != null) {
            outResult.closeQuietly();
            outResult = null;
        }
        outColumnMap = null;
    }

    @Override
    public boolean execute() throws SQLException {
        boolean hasRows = super.execute();
        if (!hasOutParameters()) {
            return hasRows;
        }
        int[] map = new int[outRegistered.length];
        int count = 0;
        for (int i = 0; i < outRegistered.length; i++) {
            if ((i == 0 && hasReturn) || outRegistered[i]) {
                map[i] = ++count;
            }
        }
        if (!hasRows) {
            throw new SQLException("A CallableStatement was executed with registered OUT parameters, but the statement returned no output columns.", "22023");
        }
        JadeiteResultSet rs = (JadeiteResultSet) getResultSet();
        if (!rs.next()) {
            closeResults();
            throw noRows();
        }
        Wire.Column[] cols = rs.columns();
        Object[] row = rs.currentRowValues();
        if (count > cols.length || (!hasReturn && count != cols.length)) {
            detachAndCloseResults();
            throw new SQLException("Registered " + count + " OUT parameter(s), but statement returned " + cols.length + " column(s).", "22023");
        }
        for (Object v : row) {
            if (v instanceof StreamBlob sb) {
                sb.retain();
            }
        }
        try {
            detachAndCloseResults();
            if (outResult != null) {
                outResult.closeQuietly();
                outResult = null;
            }
            JadeiteResultSet captured = JadeiteResultSet.inMemory(this, cols, List.<Object[]>of(row));
            captured.next();
            outColumnMap = map;
            outResult = captured;
        } catch (RuntimeException e) {
            for (Object v : row) {
                if (v instanceof StreamBlob sb) {
                    sb.release();
                }
            }
            throw e;
        }
        updateCount = -1;
        return false;
    }

    @Override
    Engine.Description describe() throws SQLException {
        int start = hasReturn ? 1 : 0;
        Wire.Writer w = new Wire.Writer().u32(params.length - start);
        for (int i = start; i < params.length; i++) {
            w.value(params[i] == UNSET ? null : params[i]);
        }
        return conn.engine().describe(conn.handle(), sql, w.toArray());
    }

    @Override
    public java.sql.ParameterMetaData getParameterMetaData() throws SQLException {
        checkOpen();
        Engine.Description d = describe();
        if (!hasReturn) {
            return new JadeiteParameterMetaData(d.params());
        }
        Wire.Column[] inner = d.params();
        Wire.Column[] all = new Wire.Column[inner.length + 1];
        Wire.Column[] cols = d.columns();
        all[0] = (cols != null && cols.length > 0) ? cols[0] : new Wire.Column("", 5, 0, 0, 0, null);
        System.arraycopy(inner, 0, all, 1, inner.length);
        return new JadeiteParameterMetaData(all);
    }

    @Override
    public long executeLargeUpdate() throws SQLException {
        if (hasOutParameters()) {
            execute();
            return 0;
        }
        return super.executeLargeUpdate();
    }

    @Override
    public ResultSet executeQuery() throws SQLException {
        return super.executeQuery();
    }

    // ---- rejestracja parametrów OUT ----

    @Override
    public void registerOutParameter(int parameterIndex, int sqlType) throws SQLException {
        checkParamIndex(parameterIndex);
        if (parts != null) {
            throw JadeiteConnection.unsupported("An OUT parameter in a text with several statements"); // nie wiadomo, której instrukcji dotyczy
        }
        outRegistered[parameterIndex - 1] = true;
    }

    @Override
    public void registerOutParameter(int parameterIndex, int sqlType, int scale) throws SQLException {
        registerOutParameter(parameterIndex, sqlType);
    }

    @Override
    public void registerOutParameter(int parameterIndex, int sqlType, String typeName) throws SQLException {
        registerOutParameter(parameterIndex, sqlType);
    }

    @Override
    public void registerOutParameter(int parameterIndex, SQLType sqlType) throws SQLException {
        registerOutParameter(parameterIndex, sqlType == null ? 0 : sqlType.getVendorTypeNumber());
    }

    @Override
    public void registerOutParameter(int parameterIndex, SQLType sqlType, int scale) throws SQLException {
        registerOutParameter(parameterIndex, sqlType);
    }

    @Override
    public void registerOutParameter(int parameterIndex, SQLType sqlType, String typeName) throws SQLException {
        registerOutParameter(parameterIndex, sqlType);
    }

    @Override
    public boolean wasNull() throws SQLException {
        checkOpen();
        return outResult != null && outResult.wasNull();
    }

    // ---- odczyt po indeksie ----

    @Override
    public String getString(int parameterIndex) throws SQLException {
        int col = outColumn(parameterIndex);
        return outResult.getString(col);
    }

    @Override
    public boolean getBoolean(int parameterIndex) throws SQLException {
        int col = outColumn(parameterIndex);
        return outResult.getBoolean(col);
    }

    @Override
    public byte getByte(int parameterIndex) throws SQLException {
        int col = outColumn(parameterIndex);
        return outResult.getByte(col);
    }

    @Override
    public short getShort(int parameterIndex) throws SQLException {
        int col = outColumn(parameterIndex);
        return outResult.getShort(col);
    }

    @Override
    public int getInt(int parameterIndex) throws SQLException {
        int col = outColumn(parameterIndex);
        return outResult.getInt(col);
    }

    @Override
    public long getLong(int parameterIndex) throws SQLException {
        int col = outColumn(parameterIndex);
        return outResult.getLong(col);
    }

    @Override
    public float getFloat(int parameterIndex) throws SQLException {
        int col = outColumn(parameterIndex);
        return outResult.getFloat(col);
    }

    @Override
    public double getDouble(int parameterIndex) throws SQLException {
        int col = outColumn(parameterIndex);
        return outResult.getDouble(col);
    }

    @Override
    @Deprecated
    public BigDecimal getBigDecimal(int parameterIndex, int scale) throws SQLException {
        int col = outColumn(parameterIndex);
        return outResult.getBigDecimal(col, scale);
    }

    @Override
    public BigDecimal getBigDecimal(int parameterIndex) throws SQLException {
        int col = outColumn(parameterIndex);
        return outResult.getBigDecimal(col);
    }

    @Override
    public byte[] getBytes(int parameterIndex) throws SQLException {
        int col = outColumn(parameterIndex);
        return outResult.getBytes(col);
    }

    @Override
    public Date getDate(int parameterIndex) throws SQLException {
        int col = outColumn(parameterIndex);
        return outResult.getDate(col);
    }

    @Override
    public Date getDate(int parameterIndex, Calendar cal) throws SQLException {
        int col = outColumn(parameterIndex);
        return outResult.getDate(col, cal);
    }

    @Override
    public Time getTime(int parameterIndex) throws SQLException {
        int col = outColumn(parameterIndex);
        return outResult.getTime(col);
    }

    @Override
    public Time getTime(int parameterIndex, Calendar cal) throws SQLException {
        int col = outColumn(parameterIndex);
        return outResult.getTime(col, cal);
    }

    @Override
    public Timestamp getTimestamp(int parameterIndex) throws SQLException {
        int col = outColumn(parameterIndex);
        return outResult.getTimestamp(col);
    }

    @Override
    public Timestamp getTimestamp(int parameterIndex, Calendar cal) throws SQLException {
        int col = outColumn(parameterIndex);
        return outResult.getTimestamp(col, cal);
    }

    @Override
    public Object getObject(int parameterIndex) throws SQLException {
        int col = outColumn(parameterIndex);
        return outResult.getObject(col);
    }

    @Override
    public Object getObject(int parameterIndex, Map<String, Class<?>> map) throws SQLException {
        int col = outColumn(parameterIndex);
        return outResult.getObject(col, map);
    }

    @Override
    public <T> T getObject(int parameterIndex, Class<T> type) throws SQLException {
        int col = outColumn(parameterIndex);
        return outResult.getObject(col, type);
    }

    @Override
    public Ref getRef(int parameterIndex) throws SQLException {
        int col = outColumn(parameterIndex);
        return outResult.getRef(col);
    }

    @Override
    public Blob getBlob(int parameterIndex) throws SQLException {
        int col = outColumn(parameterIndex);
        return outResult.getBlob(col);
    }

    @Override
    public Clob getClob(int parameterIndex) throws SQLException {
        int col = outColumn(parameterIndex);
        return outResult.getClob(col);
    }

    @Override
    public Array getArray(int parameterIndex) throws SQLException {
        int col = outColumn(parameterIndex);
        return outResult.getArray(col);
    }

    @Override
    public URL getURL(int parameterIndex) throws SQLException {
        int col = outColumn(parameterIndex);
        return outResult.getURL(col);
    }

    @Override
    public RowId getRowId(int parameterIndex) throws SQLException {
        int col = outColumn(parameterIndex);
        return outResult.getRowId(col);
    }

    @Override
    public NClob getNClob(int parameterIndex) throws SQLException {
        int col = outColumn(parameterIndex);
        return outResult.getNClob(col);
    }

    @Override
    public SQLXML getSQLXML(int parameterIndex) throws SQLException {
        int col = outColumn(parameterIndex);
        return outResult.getSQLXML(col);
    }

    @Override
    public String getNString(int parameterIndex) throws SQLException {
        int col = outColumn(parameterIndex);
        return outResult.getNString(col);
    }

    @Override
    public Reader getNCharacterStream(int parameterIndex) throws SQLException {
        int col = outColumn(parameterIndex);
        return outResult.getNCharacterStream(col);
    }

    @Override
    public Reader getCharacterStream(int parameterIndex) throws SQLException {
        int col = outColumn(parameterIndex);
        return outResult.getCharacterStream(col);
    }

    // ---- odczyt po nazwie parametru ----

    @Override
    public String getString(String parameterName) throws SQLException {
        return requireOutResult().getString(parameterName);
    }

    @Override
    public boolean getBoolean(String parameterName) throws SQLException {
        return requireOutResult().getBoolean(parameterName);
    }

    @Override
    public byte getByte(String parameterName) throws SQLException {
        return requireOutResult().getByte(parameterName);
    }

    @Override
    public short getShort(String parameterName) throws SQLException {
        return requireOutResult().getShort(parameterName);
    }

    @Override
    public int getInt(String parameterName) throws SQLException {
        return requireOutResult().getInt(parameterName);
    }

    @Override
    public long getLong(String parameterName) throws SQLException {
        return requireOutResult().getLong(parameterName);
    }

    @Override
    public float getFloat(String parameterName) throws SQLException {
        return requireOutResult().getFloat(parameterName);
    }

    @Override
    public double getDouble(String parameterName) throws SQLException {
        return requireOutResult().getDouble(parameterName);
    }

    @Override
    public BigDecimal getBigDecimal(String parameterName) throws SQLException {
        return requireOutResult().getBigDecimal(parameterName);
    }

    @Override
    public byte[] getBytes(String parameterName) throws SQLException {
        return requireOutResult().getBytes(parameterName);
    }

    @Override
    public Date getDate(String parameterName) throws SQLException {
        return requireOutResult().getDate(parameterName);
    }

    @Override
    public Date getDate(String parameterName, Calendar cal) throws SQLException {
        return requireOutResult().getDate(parameterName, cal);
    }

    @Override
    public Time getTime(String parameterName) throws SQLException {
        return requireOutResult().getTime(parameterName);
    }

    @Override
    public Time getTime(String parameterName, Calendar cal) throws SQLException {
        return requireOutResult().getTime(parameterName, cal);
    }

    @Override
    public Timestamp getTimestamp(String parameterName) throws SQLException {
        return requireOutResult().getTimestamp(parameterName);
    }

    @Override
    public Timestamp getTimestamp(String parameterName, Calendar cal) throws SQLException {
        return requireOutResult().getTimestamp(parameterName, cal);
    }

    @Override
    public Object getObject(String parameterName) throws SQLException {
        return requireOutResult().getObject(parameterName);
    }

    @Override
    public Object getObject(String parameterName, Map<String, Class<?>> map) throws SQLException {
        return requireOutResult().getObject(parameterName, map);
    }

    @Override
    public <T> T getObject(String parameterName, Class<T> type) throws SQLException {
        return requireOutResult().getObject(parameterName, type);
    }

    @Override
    public Ref getRef(String parameterName) throws SQLException {
        return requireOutResult().getRef(parameterName);
    }

    @Override
    public Blob getBlob(String parameterName) throws SQLException {
        return requireOutResult().getBlob(parameterName);
    }

    @Override
    public Clob getClob(String parameterName) throws SQLException {
        return requireOutResult().getClob(parameterName);
    }

    @Override
    public Array getArray(String parameterName) throws SQLException {
        return requireOutResult().getArray(parameterName);
    }

    @Override
    public URL getURL(String parameterName) throws SQLException {
        return requireOutResult().getURL(parameterName);
    }

    @Override
    public RowId getRowId(String parameterName) throws SQLException {
        return requireOutResult().getRowId(parameterName);
    }

    @Override
    public NClob getNClob(String parameterName) throws SQLException {
        return requireOutResult().getNClob(parameterName);
    }

    @Override
    public SQLXML getSQLXML(String parameterName) throws SQLException {
        return requireOutResult().getSQLXML(parameterName);
    }

    @Override
    public String getNString(String parameterName) throws SQLException {
        return requireOutResult().getNString(parameterName);
    }

    @Override
    public Reader getNCharacterStream(String parameterName) throws SQLException {
        return requireOutResult().getNCharacterStream(parameterName);
    }

    @Override
    public Reader getCharacterStream(String parameterName) throws SQLException {
        return requireOutResult().getCharacterStream(parameterName);
    }

    // ---- nazwane parametry wejściowe i rejestracja po nazwie ----

    @Override
    public void registerOutParameter(String parameterName, int sqlType) throws SQLException {
        registerOutParameter(named(parameterName), sqlType);
    }

    @Override
    public void registerOutParameter(String parameterName, int sqlType, int scale) throws SQLException {
        registerOutParameter(named(parameterName), sqlType, scale);
    }

    @Override
    public void registerOutParameter(String parameterName, int sqlType, String typeName) throws SQLException {
        registerOutParameter(named(parameterName), sqlType, typeName);
    }

    @Override
    public void registerOutParameter(String parameterName, SQLType sqlType) throws SQLException {
        registerOutParameter(named(parameterName), sqlType);
    }

    @Override
    public void registerOutParameter(String parameterName, SQLType sqlType, int scale) throws SQLException {
        registerOutParameter(named(parameterName), sqlType, scale);
    }

    @Override
    public void registerOutParameter(String parameterName, SQLType sqlType, String typeName) throws SQLException {
        registerOutParameter(named(parameterName), sqlType, typeName);
    }

    @Override
    public void setURL(String parameterName, URL val) throws SQLException {
        setURL(named(parameterName), val);
    }

    @Override
    public void setNull(String parameterName, int sqlType) throws SQLException {
        setNull(named(parameterName), sqlType);
    }

    @Override
    public void setBoolean(String parameterName, boolean x) throws SQLException {
        setBoolean(named(parameterName), x);
    }

    @Override
    public void setByte(String parameterName, byte x) throws SQLException {
        setByte(named(parameterName), x);
    }

    @Override
    public void setShort(String parameterName, short x) throws SQLException {
        setShort(named(parameterName), x);
    }

    @Override
    public void setInt(String parameterName, int x) throws SQLException {
        setInt(named(parameterName), x);
    }

    @Override
    public void setLong(String parameterName, long x) throws SQLException {
        setLong(named(parameterName), x);
    }

    @Override
    public void setFloat(String parameterName, float x) throws SQLException {
        setFloat(named(parameterName), x);
    }

    @Override
    public void setDouble(String parameterName, double x) throws SQLException {
        setDouble(named(parameterName), x);
    }

    @Override
    public void setBigDecimal(String parameterName, BigDecimal x) throws SQLException {
        setBigDecimal(named(parameterName), x);
    }

    @Override
    public void setString(String parameterName, String x) throws SQLException {
        setString(named(parameterName), x);
    }

    @Override
    public void setBytes(String parameterName, byte[] x) throws SQLException {
        setBytes(named(parameterName), x);
    }

    @Override
    public void setDate(String parameterName, Date x) throws SQLException {
        setDate(named(parameterName), x);
    }

    @Override
    public void setTime(String parameterName, Time x) throws SQLException {
        setTime(named(parameterName), x);
    }

    @Override
    public void setTimestamp(String parameterName, Timestamp x) throws SQLException {
        setTimestamp(named(parameterName), x);
    }

    @Override
    public void setAsciiStream(String parameterName, InputStream x, int length) throws SQLException {
        setAsciiStream(named(parameterName), x, length);
    }

    @Override
    public void setBinaryStream(String parameterName, InputStream x, int length) throws SQLException {
        setBinaryStream(named(parameterName), x, length);
    }

    @Override
    public void setObject(String parameterName, Object x, int targetSqlType, int scale) throws SQLException {
        setObject(named(parameterName), x, targetSqlType, scale);
    }

    @Override
    public void setObject(String parameterName, Object x, int targetSqlType) throws SQLException {
        setObject(named(parameterName), x, targetSqlType);
    }

    @Override
    public void setObject(String parameterName, Object x) throws SQLException {
        setObject(named(parameterName), x);
    }

    @Override
    public void setCharacterStream(String parameterName, Reader reader, int length) throws SQLException {
        setCharacterStream(named(parameterName), reader, length);
    }

    @Override
    public void setDate(String parameterName, Date x, Calendar cal) throws SQLException {
        setDate(named(parameterName), x, cal);
    }

    @Override
    public void setTime(String parameterName, Time x, Calendar cal) throws SQLException {
        setTime(named(parameterName), x, cal);
    }

    @Override
    public void setTimestamp(String parameterName, Timestamp x, Calendar cal) throws SQLException {
        setTimestamp(named(parameterName), x, cal);
    }

    @Override
    public void setNull(String parameterName, int sqlType, String typeName) throws SQLException {
        setNull(named(parameterName), sqlType, typeName);
    }

    @Override
    public void setRowId(String parameterName, RowId x) throws SQLException {
        setRowId(named(parameterName), x);
    }

    @Override
    public void setNString(String parameterName, String value) throws SQLException {
        setNString(named(parameterName), value);
    }

    @Override
    public void setNCharacterStream(String parameterName, Reader value, long length) throws SQLException {
        setNCharacterStream(named(parameterName), value, length);
    }

    @Override
    public void setNClob(String parameterName, NClob value) throws SQLException {
        setNClob(named(parameterName), value);
    }

    @Override
    public void setClob(String parameterName, Reader reader, long length) throws SQLException {
        setClob(named(parameterName), reader, length);
    }

    @Override
    public void setBlob(String parameterName, InputStream inputStream, long length) throws SQLException {
        setBlob(named(parameterName), inputStream, length);
    }

    @Override
    public void setNClob(String parameterName, Reader reader, long length) throws SQLException {
        setNClob(named(parameterName), reader, length);
    }

    @Override
    public void setSQLXML(String parameterName, SQLXML xmlObject) throws SQLException {
        setSQLXML(named(parameterName), xmlObject);
    }

    @Override
    public void setBlob(String parameterName, Blob x) throws SQLException {
        setBlob(named(parameterName), x);
    }

    @Override
    public void setClob(String parameterName, Clob x) throws SQLException {
        setClob(named(parameterName), x);
    }

    @Override
    public void setAsciiStream(String parameterName, InputStream x, long length) throws SQLException {
        setAsciiStream(named(parameterName), x, length);
    }

    @Override
    public void setBinaryStream(String parameterName, InputStream x, long length) throws SQLException {
        setBinaryStream(named(parameterName), x, length);
    }

    @Override
    public void setCharacterStream(String parameterName, Reader reader, long length) throws SQLException {
        setCharacterStream(named(parameterName), reader, length);
    }

    @Override
    public void setAsciiStream(String parameterName, InputStream x) throws SQLException {
        setAsciiStream(named(parameterName), x);
    }

    @Override
    public void setBinaryStream(String parameterName, InputStream x) throws SQLException {
        setBinaryStream(named(parameterName), x);
    }

    @Override
    public void setCharacterStream(String parameterName, Reader reader) throws SQLException {
        setCharacterStream(named(parameterName), reader);
    }

    @Override
    public void setNCharacterStream(String parameterName, Reader value) throws SQLException {
        setNCharacterStream(named(parameterName), value);
    }

    @Override
    public void setClob(String parameterName, Reader reader) throws SQLException {
        setClob(named(parameterName), reader);
    }

    @Override
    public void setBlob(String parameterName, InputStream inputStream) throws SQLException {
        setBlob(named(parameterName), inputStream);
    }

    @Override
    public void setNClob(String parameterName, Reader reader) throws SQLException {
        setNClob(named(parameterName), reader);
    }
}
