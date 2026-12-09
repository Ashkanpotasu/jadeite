package io.github.ashkanpotasu.jadeite.flyway;

import org.flywaydb.core.api.configuration.Configuration;
import org.flywaydb.core.internal.parser.Parser;
import org.flywaydb.core.internal.parser.ParsingContext;

/** Dzielenie skryptów na instrukcje: standardowy SQL ze średnikiem, jak w PostgreSQL bez bloków {@code $$}. */
final class JadeiteParser extends Parser {
    JadeiteParser(Configuration configuration, ParsingContext context) {
        super(configuration, context, 3);
    }
}
