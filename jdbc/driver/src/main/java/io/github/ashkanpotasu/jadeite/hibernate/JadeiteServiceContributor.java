package io.github.ashkanpotasu.jadeite.hibernate;

import org.hibernate.boot.registry.StandardServiceRegistryBuilder;
import org.hibernate.service.spi.ServiceContributor;

/**
 * Zgłasza {@link JadeiteDialectResolver} w Hibernate 5, które nie szuka rozpoznawania dialektów przez {@code META-INF/services}
 * (robi to dopiero Hibernate 6). Dzięki temu także tam nie trzeba ustawiać {@code hibernate.dialect}.
 */
public final class JadeiteServiceContributor implements ServiceContributor {
    private static final String RESOLVERS = "hibernate.dialect_resolvers";

    @Override
    public void contribute(StandardServiceRegistryBuilder builder) {
        if (!JadeiteDialectResolver.isHibernate5()) {
            return;
        }
        String ours = JadeiteDialectResolver.class.getName();
        Object others = builder.getSettings().get(RESOLVERS); // ustawione przez użytkownika mają pierwszeństwo
        builder.applySetting(RESOLVERS, others == null || others.toString().isBlank() ? ours : others + "," + ours);
    }
}
