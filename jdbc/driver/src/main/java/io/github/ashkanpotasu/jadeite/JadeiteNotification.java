package io.github.ashkanpotasu.jadeite;

/**
 * Powiadomienie wysłane przez {@code NOTIFY} albo {@code pg_notify}, odebrane przez {@link JadeiteConnection#getNotifications()}.
 *
 * @param channel nazwa kanału
 * @param payload treść; pusty tekst, gdy {@code NOTIFY} jej nie podało
 */
public record JadeiteNotification(String channel, String payload) {}
