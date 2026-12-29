package io.github.ashkanpotasu.jadeite.hibernate;

import org.hibernate.boot.registry.StandardServiceRegistryBuilder;
import org.hibernate.service.spi.ServiceContributor;

/**
 * Registers {@link JadeiteDialectResolver} automatically under Hibernate 5.6.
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
