package io.github.ashkanpotasu.jadeite;

import java.time.Instant;

/**
 * Wynik {@link JadeiteDriver#restore}.
 *
 * @param commit  numer ostatniej transakcji w odtworzonej bazie
 * @param time    chwila jej zatwierdzenia albo {@code null}, gdy z archiwum nie zastosowano niczego
 * @param applied ile transakcji zastosowano z archiwum
 */
public record RestoreResult(long commit, Instant time, long applied) {}
