package io.github.ashkanpotasu.jadeite.flyway;

import java.io.IOException;
import java.util.List;
import org.flywaydb.core.api.configuration.Configuration;
import org.flywaydb.core.internal.parser.Parser;
import org.flywaydb.core.internal.parser.ParserContext;
import org.flywaydb.core.internal.parser.ParsingContext;
import org.flywaydb.core.internal.parser.PeekingReader;
import org.flywaydb.core.internal.parser.Token;
import org.flywaydb.core.internal.parser.TokenType;

/**
 * Dzielenie skryptów na instrukcje: standardowy SQL ze średnikiem, napisy w dolarach ({@code $$...$$}) i treść funkcji
 * {@code BEGIN ATOMIC ... END}, jak w PostgreSQL.
 */
final class JadeiteParser extends Parser {
    JadeiteParser(Configuration configuration, ParsingContext context) {
        super(configuration, context, 3);
    }

    /** Średniki w {@code BEGIN ATOMIC ... END} nie kończą instrukcji; {@code CASE} w środku też kończy się słowem {@code END}. */
    @Override
    protected void adjustBlockDepth(ParserContext context, List<Token> tokens, Token keyword, PeekingReader reader) {
        String word = keyword.getText();
        if (context.getBlockDepth() == 0) {
            if ("ATOMIC".equalsIgnoreCase(word) && lastTokenIs(tokens, context.getParensDepth(), "BEGIN")) {
                context.increaseBlockDepth("ATOMIC");
            }
        } else if ("CASE".equalsIgnoreCase(word)) {
            context.increaseBlockDepth("CASE");
        } else if ("END".equalsIgnoreCase(word)) {
            context.decreaseBlockDepth();
        }
    }

    @Override
    protected char getAlternativeStringLiteralQuote() {
        return '$';
    }

    @Override
    protected boolean isAlternativeStringLiteral(String peek) {
        if (peek.length() < 2 || peek.charAt(0) != '$') {
            return false;
        }
        char c = peek.charAt(1);
        return c == '$' || isTagStart(c);
    }

    /** Pomija wszystko do takiego samego znacznika ({@code $$} albo {@code $nazwa$}), także średniki w treści funkcji. */
    @Override
    protected Token handleAlternativeStringLiteral(PeekingReader reader, ParserContext context, int pos, int line, int col) throws IOException {
        String look = reader.peek(128);
        int tagLen = dollarTagLength(look);
        if (tagLen == 0) {
            reader.swallow(1);
            return new Token(TokenType.SYMBOL, pos, line, col, "$", "$", context.getParensDepth());
        }
        String tag = look.substring(0, tagLen);
        reader.swallow(tagLen);
        reader.swallowUntilExcluding(tag);
        reader.swallow(tag.length());
        return new Token(TokenType.STRING, pos, line, col, null, null, context.getParensDepth());
    }

    private static int dollarTagLength(String s) {
        if (s.length() < 2 || s.charAt(0) != '$') {
            return 0;
        }
        if (s.charAt(1) == '$') {
            return 2;
        }
        if (!isTagStart(s.charAt(1))) {
            return 0;
        }
        for (int i = 2; i < s.length(); i++) {
            char c = s.charAt(i);
            if (c == '$') {
                return i + 1;
            }
            if (!isTagPart(c)) {
                return 0;
            }
        }
        return 0;
    }

    private static boolean isTagStart(char c) {
        return (c >= 'A' && c <= 'Z') || (c >= 'a' && c <= 'z') || c == '_';
    }

    private static boolean isTagPart(char c) {
        return isTagStart(c) || (c >= '0' && c <= '9');
    }
}
