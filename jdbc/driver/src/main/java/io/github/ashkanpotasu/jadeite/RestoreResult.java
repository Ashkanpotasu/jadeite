package io.github.ashkanpotasu.jadeite;

import java.time.Instant;

/**
 * Summary returned by {@link JadeiteDriver#restore}.
 *
 * @param commit  commit number of the last transaction in the restored database
 * @param time    commit timestamp of the last applied transaction, or {@code null} if none were replayed
 * @param applied number of transactions replayed from the WAL archive
 */
public record RestoreResult(long commit, Instant time, long applied) {}
