package io.github.ashkanpotasu.jadeite;

/**
 * Notification emitted by {@code NOTIFY} or {@code pg_notify} and received via {@link JadeiteConnection#getNotifications()}.
 *
 * @param channel channel name
 * @param payload notification payload (empty string if omitted in {@code NOTIFY})
 */
public record JadeiteNotification(String channel, String payload) {}
