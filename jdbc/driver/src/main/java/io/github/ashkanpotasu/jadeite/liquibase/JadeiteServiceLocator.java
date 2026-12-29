package io.github.ashkanpotasu.jadeite.liquibase;

import java.util.ArrayList;
import java.util.Iterator;
import java.util.List;
import java.util.ServiceLoader;

import liquibase.Scope;
import liquibase.exception.ServiceNotFoundException;
import liquibase.servicelocator.StandardServiceLocator;

/**
 * Liquibase service locator that skips unloadable database classes instead of aborting startup.
 * Active only on Liquibase 4, which cannot load the Liquibase 5 database class bundled in the same JAR.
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
