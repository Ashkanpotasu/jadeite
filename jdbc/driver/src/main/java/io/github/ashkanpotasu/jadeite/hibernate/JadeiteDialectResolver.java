package io.github.ashkanpotasu.jadeite.hibernate;

import org.hibernate.dialect.Dialect;
import org.hibernate.engine.jdbc.dialect.spi.DialectResolutionInfo;
import org.hibernate.engine.jdbc.dialect.spi.DialectResolver;

/**
 * Wybiera {@link JadeiteDialect} (Hibernate 6 i 7) albo {@code JadeiteHibernate5Dialect} dla połączeń z Jadeite. Hibernate znajduje
 * go przez {@code META-INF/services}.
 */
public final class JadeiteDialectResolver implements DialectResolver {
    private static final long serialVersionUID = 1L;

    @Override
    public Dialect resolveDialect(DialectResolutionInfo info) {
        if (!"Jadeite".equals(info.getDatabaseName())) {
            return null;
        }
        return isHibernate5() ? hibernate5() : new JadeiteDialect(info);
    }

    /** Wersję bazy jako {@code DatabaseVersion} Hibernate opisuje dopiero od 6.0. */
    static boolean isHibernate5() {
        try {
            Class.forName("org.hibernate.dialect.DatabaseVersion", false, Dialect.class.getClassLoader());
            return false;
        } catch (ClassNotFoundException e) {
            return true;
        }
    }

    /** Przez nazwę: ta klasa jest skompilowana z Hibernate 5.6 i z nowszym się nie ładuje. */
    private static Dialect hibernate5() {
        try {
            return (Dialect) Class.forName("io.github.ashkanpotasu.jadeite.hibernate.JadeiteHibernate5Dialect")
                    .getConstructor().newInstance();
        } catch (ReflectiveOperationException e) {
            throw new IllegalStateException("cannot create the Jadeite dialect for Hibernate 5", e);
        }
    }
}
