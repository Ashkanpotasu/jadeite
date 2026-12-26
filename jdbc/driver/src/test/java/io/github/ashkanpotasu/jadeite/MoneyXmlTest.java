package io.github.ashkanpotasu.jadeite;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.math.BigDecimal;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.SQLXML;
import java.sql.Statement;
import java.sql.Types;
import javax.xml.transform.TransformerFactory;
import javax.xml.transform.dom.DOMResult;
import javax.xml.transform.dom.DOMSource;
import javax.xml.transform.sax.SAXResult;
import javax.xml.transform.sax.SAXSource;
import javax.xml.transform.stax.StAXResult;
import javax.xml.transform.stax.StAXSource;
import javax.xml.transform.stream.StreamResult;
import javax.xml.transform.stream.StreamSource;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;

/** Kwoty {@code money} i dokumenty {@code xml} (0.13.0, 25e). */
class MoneyXmlTest {

    @Test
    void local() throws Exception {
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:mem:")) {
            money(c);
            xml(c);
            sources(c);
        }
    }

    @Test
    void overTcp(@TempDir Path dir) throws Exception {
        try (JadeiteServer server = new JadeiteServer(0, dir)) {
            server.start();
            try (Connection c = DriverManager.getConnection("jdbc:jadeite:tcp://127.0.0.1:" + server.port() + "/m.jdt")) {
                money(c);
                xml(c);
            }
        }
    }

    private static void money(Connection c) throws Exception {
        try (Statement s = c.createStatement()) {
            s.execute("CREATE TABLE bill (id int PRIMARY KEY, amount money, parts money[])");
        }
        try (var p = c.prepareStatement("INSERT INTO bill VALUES (?, ?, ?)")) {
            assertEquals("money", p.getParameterMetaData().getParameterTypeName(2));
            p.setInt(1, 1);
            p.setBigDecimal(2, new BigDecimal("1234.56"));
            p.setArray(3, c.createArrayOf("money", new Object[] {"$1.50", null, "2"}));
            p.executeUpdate();
            p.setInt(1, 2);
            p.setObject(2, "-$1,000,000.05", Types.OTHER);
            p.setNull(3, Types.ARRAY);
            p.executeUpdate();
            p.setInt(1, 3);
            p.setNull(2, Types.DOUBLE);
            p.executeUpdate();
        }
        try (Statement s = c.createStatement(); ResultSet r = s.executeQuery("SELECT amount, parts FROM bill ORDER BY id")) {
            assertEquals("money", r.getMetaData().getColumnTypeName(1));
            assertEquals(Types.DOUBLE, r.getMetaData().getColumnType(1));
            assertEquals("java.lang.Double", r.getMetaData().getColumnClassName(1));
            assertEquals("_money", r.getMetaData().getColumnTypeName(2));
            assertTrue(r.next());
            assertEquals("$1,234.56", r.getString(1));
            assertEquals(1234.56, r.getObject(1));
            assertEquals(1234.56, r.getDouble(1));
            assertEquals(new BigDecimal("1234.56"), r.getBigDecimal(1));
            assertEquals(1234, r.getInt(1));
            assertArrayEquals(new Object[] {"$1.50", null, "$2.00"}, (Object[]) r.getArray(2).getArray());
            assertTrue(r.next());
            assertEquals(new BigDecimal("-1000000.05"), r.getObject(1, BigDecimal.class));
            assertTrue(r.next());
            assertNull(r.getObject(1));
            assertEquals(0, r.getDouble(1));
            assertTrue(r.wasNull());
        }
        // inna waluta zmienia tylko tekst; liczby są te same
        try (Statement s = c.createStatement()) {
            s.execute("SET lc_monetary = 'pl_PL.UTF-8'");
            try (var p = c.prepareStatement("UPDATE bill SET amount = ? WHERE id = 3")) {
                p.setObject(1, "-2 500,75 zł", Types.OTHER);
                assertEquals(1, p.executeUpdate());
            }
            try (ResultSet r = s.executeQuery("SELECT amount, parts, ROW(amount) FROM bill ORDER BY id")) {
                assertTrue(r.next());
                assertEquals("1\u202f234,56 zł", r.getString(1));
                assertEquals("1\u202f234,56 zł", r.getObject(1, String.class));
                assertEquals(1234.56, r.getObject(1));
                assertEquals(new BigDecimal("1234.56"), r.getBigDecimal(1));
                assertEquals(1234L, r.getLong(1));
                assertArrayEquals(new Object[] {"1,50 zł", null, "2,00 zł"}, (Object[]) r.getArray(2).getArray());
                assertTrue(r.next());
                assertTrue(r.next());
                assertEquals(new BigDecimal("-2500.75"), r.getBigDecimal(1));
            }
            assertEquals("22023", assertThrows(SQLException.class, () -> s.execute("SET lc_monetary = 'ja_JP'")).getSQLState());
            s.execute("RESET lc_monetary");
            try (ResultSet r = s.executeQuery("SELECT amount FROM bill WHERE id = 3")) {
                assertTrue(r.next());
                assertEquals("-$2,500.75", r.getString(1));
            }
        }
        try (ResultSet r = c.getMetaData().getColumns(null, null, "bill", "amount")) {
            assertTrue(r.next());
            assertEquals(Types.DOUBLE, r.getInt("DATA_TYPE"));
            assertEquals("money", r.getString("TYPE_NAME"));
        }
    }

    private static void xml(Connection c) throws Exception {
        try (Statement s = c.createStatement()) {
            s.execute("CREATE TABLE doc (id int PRIMARY KEY, body xml)");
        }
        try (var p = c.prepareStatement("INSERT INTO doc VALUES (?, ?)")) {
            assertEquals("xml", p.getParameterMetaData().getParameterTypeName(2));
            SQLXML x = c.createSQLXML();
            x.setString("<a>ż</a>");
            p.setInt(1, 1);
            p.setSQLXML(2, x);
            p.executeUpdate();
            x = c.createSQLXML();
            x.setBinaryStream().write("<?xml version=\"1.0\" encoding=\"ISO-8859-2\"?><b>ż</b>".getBytes("ISO-8859-2"));
            p.setInt(1, 2);
            p.setObject(2, x);
            p.executeUpdate();
            p.setInt(1, 3);
            p.setObject(2, "<c/>", Types.SQLXML);
            p.executeUpdate();
            p.setInt(1, 4);
            p.setSQLXML(2, null);
            p.executeUpdate();
            p.setInt(1, 5);
            p.setObject(2, "<broken>", Types.SQLXML);
            assertEquals("2200N", assertThrows(SQLException.class, p::executeUpdate).getSQLState());
        }
        try (Statement s = c.createStatement(); ResultSet r = s.executeQuery("SELECT body, xpath('/a/text()', body) FROM doc WHERE id = 1")) {
            assertEquals("xml", r.getMetaData().getColumnTypeName(1));
            assertEquals(Types.SQLXML, r.getMetaData().getColumnType(1));
            assertEquals("java.sql.SQLXML", r.getMetaData().getColumnClassName(1));
            assertTrue(r.next());
            assertEquals("<a>ż</a>", r.getString(1));
            SQLXML x = r.getSQLXML(1);
            assertEquals("<a>ż</a>", x.getString());
            assertEquals("<a>ż</a>", new String(x.getBinaryStream().readAllBytes(), StandardCharsets.UTF_8));
            assertThrows(SQLException.class, () -> x.setString("<b/>"));
            x.free();
            assertThrows(SQLException.class, x::getString);
            assertEquals("<a>ż</a>", ((SQLXML) r.getObject(1)).getString());
            assertEquals("<a>ż</a>", r.getObject(1, SQLXML.class).getString());
            assertArrayEquals(new Object[] {"ż"}, (Object[]) r.getArray(2).getArray());
        }
        try (Statement s = c.createStatement(); ResultSet r = s.executeQuery("SELECT body FROM doc WHERE id > 1 ORDER BY id")) {
            assertTrue(r.next());
            assertTrue(r.getString(1).endsWith("<b>ż</b>"), r.getString(1));
            assertTrue(r.next());
            assertEquals("<c/>", r.getString(1));
            assertTrue(r.next());
            assertNull(r.getSQLXML(1));
            assertNull(r.getObject(1));
            assertFalse(r.next());
        }
        try (ResultSet r = c.getMetaData().getColumns(null, null, "doc", "body")) {
            assertTrue(r.next());
            assertEquals(Types.SQLXML, r.getInt("DATA_TYPE"));
        }
    }

    private static void sources(Connection c) throws Exception {
        var copy = TransformerFactory.newInstance().newTransformer();
        copy.setOutputProperty("omit-xml-declaration", "yes");
        for (var type : java.util.List.of(DOMSource.class, SAXSource.class, StreamSource.class, StAXSource.class)) {
            SQLXML from = c.createSQLXML();
            from.setString("<r><i n=\"1\">x</i></r>");
            for (var result : java.util.List.of(DOMResult.class, SAXResult.class, StreamResult.class, StAXResult.class)) {
                SQLXML to = c.createSQLXML();
                copy.transform(from.getSource(type), to.setResult(result));
                assertTrue(to.getString().endsWith("<r><i n=\"1\">x</i></r>"), type + " " + result + ": " + to.getString());
            }
        }
        // zewnętrzna encja nie może wczytać pliku
        Path secret = Files.createTempFile("jadeite", ".txt");
        try {
            Files.writeString(secret, "secret");
            for (var type : java.util.List.of(DOMSource.class, SAXSource.class, StAXSource.class)) {
                SQLXML x = c.createSQLXML();
                x.setString("<!DOCTYPE a [<!ENTITY e SYSTEM \"" + secret.toUri() + "\">]><a>&e;</a>");
                SQLXML to = c.createSQLXML();
                try {
                    copy.transform(x.getSource(type), to.setResult(StreamResult.class));
                } catch (SQLException | javax.xml.transform.TransformerException e) {
                    continue;
                }
                assertFalse(to.getString().contains("secret"), type.toString());
            }
        } finally {
            Files.delete(secret);
        }
    }
}
