#!/usr/bin/env bash
# No file names a domain the project does not hold. The project's domain is
# `usevesta.org` (the pairing domain, `vesta_link::PAIRING_DOMAIN`, is on it:
# `pairing.md`, "QR payload"); any other `usevesta.<name>` belongs to someone
# else or was never registered. Nothing in the repository names one,
# documents included, outside the one sentence in
# `docs/architecture/pairing.md` that records why the pairing domain changed:
# there each such name at most once, all on one line.
#
# Every file counts: tracked, or new and not ignored. Each is read in lower
# case (ASCII), with the ways code and URLs spell a dot (`\\.`, `\.`, `[.]`,
# `%2e`) written as one. Reverse-DNS identifiers (`org.usevesta.…`, and `com.`
# ones) name no domain, nor does `usevesta.` followed by no name (a format
# string).
#
# Moved here from `crates/vesta-link/tests/pairing_domain.rs` so that a pull
# request of documents alone is checked too; that test keeps what only code
# can change: every host the app claims is the pairing domain.
#
#   bash .github/guards/domains-the-project-does-not-hold.sh
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

# What every file is searched with. Prints `path<TAB>line<TAB>name` for each
# other domain found in the files named on standard input (NUL-separated),
# or, with `--self-test`, checks itself on text built from pieces (so that
# this file names none of them).
read -r -d '' FIND <<'PERL' || true
use strict;
use warnings;

my $ours = 'org';

# Each `usevesta.<name>` in $text that is not the project's domain, as
# [line, name].
sub other_domains {
    my ($text) = @_;
    $text =~ tr/A-Z/a-z/;
    $text =~ s/\\\\\.|\\\.|\[\.\]|%2e/./g;
    my @found;
    while ($text =~ /(?=usevesta\.)/g) {
        my $at = pos($text);
        my $before = $at >= 4 ? substr($text, $at - 4, 4) : substr($text, 0, $at);
        next if $before eq 'com.' || $before eq 'org.';
        my ($word) = substr($text, $at + 9) =~ /\A([a-z0-9-]*)/;
        next if $word eq '' || $word eq $ours;
        my $line = 1 + (substr($text, 0, $at) =~ tr/\n//);
        push @found, [$line, "usevesta.$word"];
    }
    return @found;
}

if (@ARGV && $ARGV[0] eq '--self-test') {
    my $name = 'usevesta';
    my @cases = (
        ["x\nhttps://pair.$name." . 'com' . '/p#', ["2:$name.com"]],
        ["^https://pair\\.$name\\." . 'dev' . '/p#', ["1:$name.dev"]],
        ["$name\[.]" . 'APP' . " and $name%2E" . 'com', ["1:$name.app", "1:$name.com"]],
        ["pair.$name.$ours com.$name.app org.$name.panel pair.$name.{}", []],
    );
    my $failed = 0;
    for my $case (@cases) {
        my ($text, $want) = @$case;
        my $got = join ',', map { "$_->[0]:$_->[1]" } other_domains($text);
        my $expected = join ',', @$want;
        next if $got eq $expected;
        print STDERR "self-test: found [$got], expected [$expected]\n";
        $failed = 1;
    }
    exit $failed;
}

local $/ = "\0";
while (my $path = <STDIN>) {
    chomp $path;
    next if $path eq '';
    open(my $fh, '<:raw', $path) or next;
    my $bytes = do { local $/; <$fh> };
    close $fh;
    next unless defined $bytes;
    print "$path\t$_->[0]\t$_->[1]\n" for other_domains($bytes);
}
PERL

perl -e "$FIND" -- --self-test

RECORD=docs/architecture/pairing.md
found=$(git ls-files -z --cached --others --exclude-standard | perl -e "$FIND")

failed=0
elsewhere=$(printf '%s' "$found" | awk -F '\t' -v record="$RECORD" '$1 != record')
if [ -n "$elsewhere" ]; then
  while IFS=$'\t' read -r path line name; do
    echo "::error file=$path,line=$line::$name is not the project's domain (usevesta.org); the pairing domain is pair.usevesta.org."
  done <<<"$elsewhere"
  failed=1
fi

recorded=$(printf '%s' "$found" | awk -F '\t' -v record="$RECORD" '$1 == record')
if [ -n "$recorded" ]; then
  names=$(cut -f3 <<<"$recorded" | sort)
  if [ "$(uniq <<<"$names" | wc -l)" -ne "$(wc -l <<<"$names")" ]; then
    echo "::error file=$RECORD::$RECORD names one more than once: $(tr '\n' ' ' <<<"$recorded")"
    failed=1
  fi
  if [ "$(cut -f2 <<<"$recorded" | uniq | wc -l)" -gt 1 ]; then
    echo "::error file=$RECORD::$RECORD names them only in the one sentence that says why the pairing domain changed: lines $(cut -f2 <<<"$recorded" | uniq | tr '\n' ' ')"
    failed=1
  fi
fi

[ "$failed" -eq 0 ] && echo "No file names a domain the project does not hold."
exit "$failed"
