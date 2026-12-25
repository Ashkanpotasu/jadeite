package io.github.ashkanpotasu.jadeite;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.nio.file.Path;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.PreparedStatement;
import java.sql.SQLException;
import java.sql.Savepoint;
import java.sql.Statement;
import java.util.List;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.TimeUnit;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.Timeout;
import org.junit.jupiter.api.io.TempDir;

/** {@code LISTEN}/{@code NOTIFY} przez JDBC (0.12.0, 24e). */
@Timeout(60)
class NotificationTest {
    @TempDir
    Path dir;

    private interface Body {
        void run(JadeiteConnection listener, Connection sender) throws Exception;
    }

    /** To samo w procesie i przez serwer. */
    private void both(Body body) throws Exception {
        run("jdbc:jadeite:mem:notifications", body);
        JadeiteServer server = new JadeiteServer(0, dir);
        server.start();
        try {
            run("jdbc:jadeite:tcp://127.0.0.1:" + server.port() + "/notifications.jdt", body);
        } finally {
            server.close();
        }
    }

    private static void run(String url, Body body) throws Exception {
        try (Connection a = DriverManager.getConnection(url); Connection b = DriverManager.getConnection(url)) {
            body.run(a.unwrap(JadeiteConnection.class), b);
        }
    }

    private static void sql(Connection c, String... list) throws SQLException {
        try (Statement s = c.createStatement()) {
            for (String sql : list) {
                s.execute(sql);
            }
        }
    }

    private static JadeiteNotification n(String channel, String payload) {
        return new JadeiteNotification(channel, payload);
    }

    @Test
    void notificationsArrive() throws Exception {
        both((a, b) -> {
            sql(a, "LISTEN orders");
            assertEquals(List.of(), a.getNotifications());
            sql(b, "NOTIFY orders", "NOTIFY orders, 'zażółć'", "NOTIFY other, 'x'");
            try (PreparedStatement p = b.prepareStatement("SELECT pg_notify(?, ?)")) {
                p.setString(1, "orders");
                p.setString(2, "17");
                p.execute();
            }
            assertEquals(List.of(n("orders", ""), n("orders", "zażółć"), n("orders", "17")), a.getNotifications());
            assertEquals(List.of(), a.getNotifications(-1));
            assertEquals(List.of(), a.getNotifications(30));
            sql(a, "UNLISTEN *");
            sql(b, "NOTIFY orders");
            assertEquals(List.of(), a.getNotifications());
        });
    }

    @Test
    void transactionsDecideWhatIsSent() throws Exception {
        both((a, b) -> {
            a.setAutoCommit(false);
            sql(a, "LISTEN c");
            sql(b, "NOTIFY c, 'too early'");
            a.commit();
            b.setAutoCommit(false);
            sql(b, "NOTIFY c, '1'");
            Savepoint s = b.setSavepoint(); // jeszcze przed pierwszym zapisem
            sql(b, "NOTIFY c, 'undone'");
            b.rollback(s);
            sql(b, "CREATE TABLE IF NOT EXISTS t (id INT PRIMARY KEY)", "INSERT INTO t VALUES (1)", "SELECT pg_notify('c', '2')");
            Savepoint later = b.setSavepoint();
            sql(b, "NOTIFY c, 'undone'");
            assertThrows(SQLException.class, () -> sql(b, "INSERT INTO t VALUES (1)"));
            b.rollback(later);
            assertEquals(List.of(), a.getNotifications());
            b.commit();
            assertEquals(List.of(n("c", "1"), n("c", "2")), a.getNotifications());
            sql(b, "NOTIFY c, 'undone'");
            b.rollback();
            sql(b, "NOTIFY c, 'only this'"); // transakcja bez żadnego zapisu
            b.commit();
            assertEquals(List.of(n("c", "only this")), a.getNotifications());

            // w trakcie własnej transakcji nic nie przychodzi
            sql(a, "SELECT 1");
            sql(b, "NOTIFY c, 'later'");
            b.commit();
            assertEquals(List.of(), a.getNotifications(20));
            a.rollback();
            assertEquals(List.of(n("c", "later")), a.getNotifications());
        });
    }

    @Test
    void waitingWakesUp() throws Exception {
        both((a, b) -> {
            sql(a, "LISTEN c");
            CompletableFuture<List<JadeiteNotification>> waiting = CompletableFuture.supplyAsync(() -> {
                try {
                    return a.getNotifications(0);
                } catch (SQLException e) {
                    throw new IllegalStateException(e);
                }
            });
            Thread.sleep(400); // dłużej niż jedna porcja czekania
            assertTrue(!waiting.isDone());
            sql(b, "NOTIFY c, 'now'");
            assertEquals(List.of(n("c", "now")), waiting.get(30, TimeUnit.SECONDS));
        });
    }

    @Test
    void waitingEndsWithTheConnectionOrThread() throws Exception {
        both((a, b) -> {
            sql(a, "LISTEN c");
            Thread.currentThread().interrupt();
            assertEquals(List.of(), a.getNotifications(0));
            assertTrue(Thread.interrupted());
            CompletableFuture<String> waiting = CompletableFuture.supplyAsync(() -> {
                try {
                    return a.getNotifications(0).toString();
                } catch (SQLException e) {
                    return e.getSQLState();
                }
            });
            Thread.sleep(50);
            a.close();
            assertEquals("08003", waiting.get(30, TimeUnit.SECONDS));
            sql(b, "NOTIFY c"); // nikt już nie słucha
        });
    }

    @Test
    void socketTimeoutIsShorterThanTheWait() throws Exception {
        JadeiteServer server = new JadeiteServer(0, dir);
        server.start();
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:tcp://127.0.0.1:" + server.port() + "/short.jdt")) {
            c.setNetworkTimeout(Runnable::run, 500);
            JadeiteConnection a = c.unwrap(JadeiteConnection.class);
            sql(a, "LISTEN c");
            assertEquals(List.of(), a.getNotifications(1200));
            sql(a, "NOTIFY c, 'me'");
            assertEquals(List.of(n("c", "me")), a.getNotifications(1200));
        } finally {
            server.close();
        }
    }
}
