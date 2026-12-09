package io.github.ashkanpotasu.jadeite.hibernate;

import org.hibernate.dialect.Dialect;
import org.hibernate.engine.jdbc.dialect.spi.DialectResolutionInfo;
import org.hibernate.engine.jdbc.dialect.spi.DialectResolver;

/** Wybiera {@link JadeiteDialect} dla połączeń z Jadeite. Hibernate znajduje go przez {@code META-INF/services}. */
public final class JadeiteDialectResolver implements DialectResolver {
    private static final long serialVersionUID = 1L;

    @Override
    public Dialect resolveDialect(DialectResolutionInfo info) {
        return "Jadeite".equals(info.getDatabaseName()) ? new JadeiteDialect(info) : null;
    }
}
