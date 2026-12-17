package io.github.ashkanpotasu.jadeite.liquibase;

import java.util.ArrayList;
import java.util.Iterator;
import java.util.List;
import java.util.ServiceLoader;

import liquibase.Scope;
import liquibase.exception.ServiceNotFoundException;
import liquibase.servicelocator.StandardServiceLocator;

/**
 * Wyszukiwanie rozszerzeń Liquibase, które pomija klasę niedającą się załadować, zamiast przerwać cały program.
 *
 * <p>W tym JAR-ze jest klasa bazy dla Liquibase 5 i osobna dla Liquibase 4; w Liquibase 4 pierwszej nie da się załadować.
 * Liquibase 5 ma już taką poprawkę u siebie (pętla jak tutaj), więc tam ten lokator się nie włącza.
 */
public final class JadeiteServiceLocator extends StandardServiceLocator {
    @Override
    public int getPriority() {
        return Support.LIQUIBASE_5 ? PRIORITY_NOT_APPLICABLE : PRIORITY_DEFAULT + 1;
    }

    @Override
    public <T> List<T> findInstances(Class<T> interfaceType) throws ServiceNotFoundException {
        List<T> found = new ArrayList<>();
        Iterator<T> services = ServiceLoader.load(interfaceType, Scope.getCurrentScope().getClassLoader(true)).iterator();
        while (true) {
            try {
                if (!services.hasNext()) {
                    return List.copyOf(found);
                }
                found.add(services.next());
            } catch (LinkageError | java.util.ServiceConfigurationError e) {
                Scope.getCurrentScope().getLog(getClass()).fine("Cannot load service: " + e.getMessage(), e);
            }
        }
    }
}
