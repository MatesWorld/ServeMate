// Unit test for encode_sentencepiece_bpe: which id wins when pieces share text,
// and that encoding over the whole vocabulary (load()'s lookup) gives the same
// ids as over a range (its own lookup).

#include "gguf.h"
#include "transcribe-tokenizer.h"

#include <cstdint>
#include <cstdio>
#include <random>
#include <string>
#include <utility>
#include <vector>

namespace {

constexpr int32_t k_normal  = 1;
constexpr int32_t k_unknown = 2;
constexpr int32_t k_control = 3;

using Pieces = std::vector<std::pair<const char *, int32_t>>;
using Ids    = std::vector<int32_t>;

int g_failures = 0;

void check(bool ok, const std::string & what) {
    if (!ok) {
        std::fprintf(stderr, "FAIL: %s\n", what.c_str());
        ++g_failures;
    }
}

transcribe::Tokenizer tokenizer(const Pieces & pieces, bool typed = true) {
    std::vector<const char *> texts;
    std::vector<int32_t>      types;
    for (const auto & piece : pieces) {
        texts.push_back(piece.first);
        types.push_back(piece.second);
    }
    gguf_context * gguf = gguf_init_empty();
    gguf_set_val_str(gguf, "tokenizer.ggml.model", "unigram");
    gguf_set_arr_str(gguf, "tokenizer.ggml.tokens", texts.data(), texts.size());
    if (typed) {
        gguf_set_arr_data(gguf, "tokenizer.ggml.token_type", GGUF_TYPE_INT32, types.data(), types.size());
    }
    transcribe::Tokenizer tok;
    check(tok.load(gguf) == TRANSCRIBE_OK, "vocabulary loads");
    gguf_free(gguf);
    return tok;
}

Ids encode(const transcribe::Tokenizer & tok, const std::string & text, int lo = 0, int hi = -1) {
    Ids ids;
    check(tok.encode_sentencepiece_bpe(text, ids, lo, hi, true) == TRANSCRIBE_OK, "encodes \"" + text + "\"");
    return ids;
}

}  // namespace

int main() {
    const Pieces pieces = {
        { "<unk>", k_unknown },        // 0
        { "ab", k_control },           // 1: shares text with 4
        { "\xe2\x96\x81", k_normal },  // 2
        { "bc", k_normal },            // 3
        { "ab", k_normal },            // 4
        { "a", k_normal },             // 5
        { "b", k_normal },             // 6
        { "c", k_normal },             // 7
        { "ab", k_normal },            // 8: repeats 4
        { "<unk>", k_normal },         // 9: a second language's, typed as text
        { "ca", k_control },           // 10: never text
        { "\xe2\x96\x81", k_normal },  // 11: repeats 2
        { "a", k_normal },             // 12: repeats 5
        { "b", k_unknown },            // 13
        { "cb", k_normal },            // 14
        { "", k_normal },              // 15
        { "<", k_normal },             // 16
        { "unk>", k_normal },          // 17
        { "never used", k_normal },    // 18
    };
    const transcribe::Tokenizer tok = tokenizer(pieces);

    check(encode(tok, "ab") == Ids({ 2, 4 }), "the first text piece wins over control and repeated ones");
    check(encode(tok, "abc") == Ids({ 2, 5, 3 }), "\"bc\" merges first, as its id is below the text \"ab\"");
    check(encode(tok, "ca") == Ids({ 2, 7, 5 }), "a control-only piece never merges");
    check(encode(tok, "xy a") == Ids({ 2, 0, 2, 5 }), "a run of unknown characters is one <unk>");
    check(encode(tok, "").empty(), "empty text has no ids");

    check(encode(tok, "ab", 9, 18) == Ids({ 11, 12, 9 }), "a range uses only its own pieces and <unk>");
    check(encode(tok, "ab", 5, 18) == Ids({ 11, 8 }), "a range skips the ids before it");

    // Leaving out the last, unused piece makes the encoder build its own lookup.
    const int                   last    = static_cast<int>(pieces.size()) - 1;
    const transcribe::Tokenizer untyped = tokenizer(pieces, false);
    const char * const          parts[] = { "a", "b", "c", " ", "x", "<", "unk>", "\xc3\xa9" };
    std::mt19937                rng(7);
    for (int i = 0; i < 2000; ++i) {
        std::string text;
        for (unsigned n = rng() % 12; n > 0; --n) {
            text += parts[rng() % 8];
        }
        check(encode(tok, text) == encode(tok, text, 0, last), "whole and range agree on \"" + text + "\"");
        check(encode(untyped, text) == encode(untyped, text, 0, last), "untyped agrees on \"" + text + "\"");
    }

    if (g_failures != 0) {
        std::fprintf(stderr, "%d failure(s)\n", g_failures);
        return 1;
    }
    std::printf("tokenizer sentencepiece unit: ok\n");
    return 0;
}
