package io.github.ashkanpotasu.jadeite.flyway;

import java.io.IOException;
import org.flywaydb.core.api.configuration.Configuration;
import org.flywaydb.core.internal.parser.Parser;
import org.flywaydb.core.internal.parser.ParserContext;
import org.flywaydb.core.internal.parser.ParsingContext;
import org.flywaydb.core.internal.parser.PeekingReader;
import org.flywaydb.core.internal.parser.Token;
import org.flywaydb.core.internal.parser.TokenType;

/** Dzielenie skryptów na instrukcje: standardowy SQL ze średnikiem i napisy w dolarach ({@code $$...$$}), jak w PostgreSQL. */
final class JadeiteParser extends Parser {
    JadeiteParser(Configuration configuration, ParsingContext context) {
        super(configuration, context, 3);
    }

    @Override
    protected char getAlternativeStringLiteralQuote() {
        return '$';
    }

    /** Pomija wszystko do takiego samego znacznika ({@code $$} albo {@code $nazwa$}), także średniki w treści funkcji. */
    @Override
    protected Token handleAlternativeStringLiteral(PeekingReader reader, ParserContext context, int pos, int line, int col) throws IOException {
        String tag = (char) reader.read() + reader.readUntilIncluding('$');
        reader.swallowUntilExcluding(tag);
        reader.swallow(tag.length());
        return new Token(TokenType.STRING, pos, line, col, null, null, context.getParensDepth());
    }
}
