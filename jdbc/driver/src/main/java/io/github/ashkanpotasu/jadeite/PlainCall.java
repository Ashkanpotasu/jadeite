package io.github.ashkanpotasu.jadeite;

import java.lang.reflect.InvocationHandler;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.lang.reflect.Proxy;
import java.sql.CallableStatement;

/**
 * {@link CallableStatement} dla zwykłego SQL (np. {@code prepareCall("select current_schema()")} w Liquibase): wszystko robi
 * {@link JadeitePreparedStatement}, a metody samego {@code CallableStatement} (parametry wyjściowe i nazwane) zgłaszają błąd.
 * Pośrednik zamiast klasy, bo tych metod jest ponad sto i każda robiłaby to samo.
 */
final class PlainCall implements InvocationHandler {
    private final JadeitePreparedStatement statement;

    private PlainCall(JadeitePreparedStatement statement) {
        this.statement = statement;
    }

    static CallableStatement wrap(JadeitePreparedStatement statement) {
        CallableStatement call = (CallableStatement) Proxy.newProxyInstance(
                PlainCall.class.getClassLoader(), new Class<?>[] {CallableStatement.class}, new PlainCall(statement));
        statement.visible = call;
        return call;
    }

    @Override
    public Object invoke(Object proxy, Method method, Object[] args) throws Throwable {
        if (method.getDeclaringClass() == CallableStatement.class) {
            statement.checkOpen();
            throw JadeiteConnection.unsupported("Output and named parameters");
        }
        if (method.getName().equals("equals")) {
            return proxy == args[0];
        }
        try {
            return method.invoke(statement, args);
        } catch (InvocationTargetException e) {
            throw e.getCause();
        }
    }
}
