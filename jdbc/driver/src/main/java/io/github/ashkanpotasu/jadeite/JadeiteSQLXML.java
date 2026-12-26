package io.github.ashkanpotasu.jadeite;

import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.InputStream;
import java.io.OutputStream;
import java.io.Reader;
import java.io.StringReader;
import java.io.StringWriter;
import java.io.Writer;
import java.nio.charset.StandardCharsets;
import java.sql.SQLDataException;
import java.sql.SQLException;
import java.sql.SQLXML;
import javax.xml.XMLConstants;
import javax.xml.parsers.DocumentBuilderFactory;
import javax.xml.parsers.SAXParserFactory;
import javax.xml.stream.XMLInputFactory;
import javax.xml.stream.XMLOutputFactory;
import javax.xml.transform.OutputKeys;
import javax.xml.transform.Result;
import javax.xml.transform.Source;
import javax.xml.transform.TransformerFactory;
import javax.xml.transform.dom.DOMResult;
import javax.xml.transform.dom.DOMSource;
import javax.xml.transform.sax.SAXResult;
import javax.xml.transform.sax.SAXSource;
import javax.xml.transform.sax.SAXTransformerFactory;
import javax.xml.transform.sax.TransformerHandler;
import javax.xml.transform.stax.StAXResult;
import javax.xml.transform.stax.StAXSource;
import javax.xml.transform.stream.StreamResult;
import javax.xml.transform.stream.StreamSource;
import org.xml.sax.InputSource;

/**
 * Wartość {@code xml} jako {@link SQLXML}: tekst w pamięci. Parsery Javy działają bez DTD i zewnętrznych encji, więc dokument
 * z bazy nie wczyta pliku z dysku ani adresu z sieci.
 */
final class JadeiteSQLXML implements SQLXML {
    private String text;
    /** Zapis rozpoczęty przez {@code setBinaryStream}, {@code setCharacterStream} albo {@code setResult}; tekst powstaje przy odczycie. */
    private Pending pending;
    private boolean freed;

    private interface Pending {
        String text() throws Exception;
    }

    /** Pusta wartość do wypełnienia ({@code Connection.createSQLXML}). */
    JadeiteSQLXML() {
    }

    JadeiteSQLXML(String text) {
        this.text = text;
    }

    private void check() throws SQLException {
        if (freed) {
            throw JadeiteBlob.freed("SQLXML");
        }
    }

    private void checkEmpty() throws SQLException {
        check();
        if (text != null || pending != null) {
            throw new SQLException("This SQLXML object has already been initialized, so you cannot manipulate it further.", "55000");
        }
    }

    private static SQLException broken(Exception e) {
        return new SQLDataException("Unable to process XML data: " + e.getMessage(), "2200N", e);
    }

    @Override
    public void free() {
        freed = true;
        text = null;
        pending = null;
    }

    @Override
    public String getString() throws SQLException {
        check();
        if (pending != null) {
            try {
                text = pending.text();
            } catch (Exception e) {
                throw broken(e);
            }
            pending = null;
        }
        return text;
    }

    @Override
    public InputStream getBinaryStream() throws SQLException {
        String s = getString();
        return s == null ? null : new ByteArrayInputStream(s.getBytes(StandardCharsets.UTF_8));
    }

    @Override
    public Reader getCharacterStream() throws SQLException {
        String s = getString();
        return s == null ? null : new StringReader(s);
    }

    @Override
    public void setString(String value) throws SQLException {
        checkEmpty();
        text = value;
    }

    @Override
    public OutputStream setBinaryStream() throws SQLException {
        checkEmpty();
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        pending = () -> decode(out.toByteArray());
        return out;
    }

    /** Bajty na tekst w kodowaniu z deklaracji dokumentu (bez deklaracji: UTF-8). */
    private static String decode(byte[] bytes) throws Exception {
        var in = inputFactory().createXMLStreamReader(new ByteArrayInputStream(bytes));
        String encoding = in.getCharacterEncodingScheme() != null ? in.getCharacterEncodingScheme() : in.getEncoding();
        in.close();
        return new String(bytes, encoding == null ? StandardCharsets.UTF_8.name() : encoding);
    }

    @Override
    public Writer setCharacterStream() throws SQLException {
        checkEmpty();
        StringWriter out = new StringWriter();
        pending = out::toString;
        return out;
    }

    // ---- Source i Result ----

    private static XMLInputFactory inputFactory() {
        XMLInputFactory f = XMLInputFactory.newInstance();
        f.setProperty(XMLInputFactory.SUPPORT_DTD, false);
        f.setProperty(XMLInputFactory.IS_SUPPORTING_EXTERNAL_ENTITIES, false);
        return f;
    }

    private static TransformerFactory transformers() throws Exception {
        TransformerFactory f = TransformerFactory.newInstance();
        f.setFeature(XMLConstants.FEATURE_SECURE_PROCESSING, true);
        return f;
    }

    private static final String NO_DTD = "http://apache.org/xml/features/disallow-doctype-decl";

    @Override
    public <T extends Source> T getSource(Class<T> type) throws SQLException {
        String s = getString();
        if (s == null) {
            return null;
        }
        try {
            Source out;
            if (type == null || type == DOMSource.class) {
                DocumentBuilderFactory f = DocumentBuilderFactory.newInstance();
                f.setFeature(NO_DTD, true);
                f.setNamespaceAware(true);
                var builder = f.newDocumentBuilder();
                builder.setErrorHandler(new org.xml.sax.helpers.DefaultHandler()); // domyślny pisze na konsolę
                out = new DOMSource(builder.parse(new InputSource(new StringReader(s))));
            } else if (type == SAXSource.class) {
                SAXParserFactory f = SAXParserFactory.newInstance();
                f.setFeature(NO_DTD, true);
                f.setNamespaceAware(true);
                out = new SAXSource(f.newSAXParser().getXMLReader(), new InputSource(new StringReader(s)));
            } else if (type == StreamSource.class) {
                out = new StreamSource(new StringReader(s));
            } else if (type == StAXSource.class) {
                out = new StAXSource(inputFactory().createXMLStreamReader(new StringReader(s)));
            } else {
                throw new SQLException("Unknown XML Source class: " + type, "22023");
            }
            @SuppressWarnings("unchecked")
            T result = (T) out;
            return result;
        } catch (SQLException e) {
            throw e;
        } catch (Exception e) {
            throw broken(e);
        }
    }

    @Override
    public <T extends Result> T setResult(Class<T> type) throws SQLException {
        checkEmpty();
        try {
            StringWriter writer = new StringWriter();
            Result out;
            Pending done = writer::toString;
            if (type == null || type == DOMResult.class) {
                DOMResult dom = new DOMResult();
                done = () -> {
                    var t = transformers().newTransformer();
                    t.setOutputProperty(OutputKeys.OMIT_XML_DECLARATION, "yes");
                    t.transform(new DOMSource(dom.getNode()), new StreamResult(writer));
                    return writer.toString();
                };
                out = dom;
            } else if (type == SAXResult.class) {
                TransformerHandler handler = ((SAXTransformerFactory) transformers()).newTransformerHandler();
                handler.getTransformer().setOutputProperty(OutputKeys.OMIT_XML_DECLARATION, "yes");
                handler.setResult(new StreamResult(writer));
                out = new SAXResult(handler);
            } else if (type == StreamResult.class) {
                out = new StreamResult(writer);
            } else if (type == StAXResult.class) {
                out = new StAXResult(XMLOutputFactory.newInstance().createXMLStreamWriter(writer));
            } else {
                throw new SQLException("Unknown XML Result class: " + type, "22023");
            }
            pending = done;
            @SuppressWarnings("unchecked")
            T result = (T) out;
            return result;
        } catch (SQLException e) {
            throw e;
        } catch (Exception e) {
            throw broken(e);
        }
    }
}
