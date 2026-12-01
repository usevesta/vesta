#!/usr/bin/env bash
# The app's identifier is `org.usevesta.app`, under the domain the project
# holds (`usevesta.org`), and the plugins' packages are `org.usevesta.*`. The
# identifier it had before named a domain the project does not hold: no file
# names it, or a package under it, documents included, outside the one
# sentence of the README that records the change (there once).
#
# Every file counts: tracked, or new and not ignored. Each is read in lower
# case (ASCII), with `\\.` and then `\.` written as a dot, and the old prefix
# is found however its dot is written: `x.y`, `x_y` (JNI symbols) or `x/y`
# (JNI class names). `x/y` right after a dot, as in a GitHub address, is a
# web address's path (the GitHub organisation), not the identifier.
#
# Moved here from `apps/tauri/src-tauri/tests/app_identifier.rs` so that a
# pull request of documents alone is checked too; that test keeps what only
# code can change: each platform's own record of the identifier says
# `org.usevesta.app`.
#
#   bash .github/guards/the-old-app-identifier.sh
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

# What every file is searched with. Prints `path<TAB>line` for each place the
# old prefix is named in the files named on standard input (NUL-separated),
# or, with `--self-test`, checks itself on text built from pieces (so that
# this file does not hold the old prefix).
read -r -d '' FIND <<'PERL' || true
use strict;
use warnings;

# The old prefix, in pieces.
my ($head, $tail) = ('com', 'usevesta');

# The line of each place $text names the old prefix.
sub old_names {
    my ($text) = @_;
    $text =~ tr/A-Z/a-z/;
    $text =~ s/\\\\\././g;
    $text =~ s/\\\././g;
    my @lines;
    for my $separator ('.', '_', '/') {
        my $name = "$head$separator$tail";
        while ($text =~ /\Q$name\E/g) {
            my $at = pos($text) - length $name;
            next if $separator eq '/' && $at > 0 && substr($text, $at - 1, 1) eq '.';
            push @lines, 1 + (substr($text, 0, $at) =~ tr/\n//);
        }
    }
    return sort { $a <=> $b } @lines;
}

if (@ARGV && $ARGV[0] eq '--self-test') {
    my $text = "a $head.$tail.app\nb Java_${head}_${tail}_panel\nc \"$head/$tail/phone/KeySeal\"\n"
        . "d $head\\.$tail\\.app\ne https://github.$head/$tail/vesta\nf org.$tail.app\n";
    my $got = join ',', old_names($text);
    exit 0 if $got eq '1,2,3,4';
    print STDERR "self-test: found on lines [$got], expected [1,2,3,4]\n";
    exit 1;
}

local $/ = "\0";
while (my $path = <STDIN>) {
    chomp $path;
    next if $path eq '';
    open(my $fh, '<:raw', $path) or next;
    my $bytes = do { local $/; <$fh> };
    close $fh;
    next unless defined $bytes;
    print "$path\t$_\n" for old_names($bytes);
}
PERL

perl -e "$FIND" -- --self-test

RECORD=README.md
# During a merge, a file with conflicts is listed once per stage.
found=$(git ls-files -z --cached --others --exclude-standard | sort -zu | perl -e "$FIND")

failed=0
elsewhere=$(printf '%s' "$found" | awk -F '\t' -v record="$RECORD" '$1 != record')
if [ -n "$elsewhere" ]; then
  while IFS=$'\t' read -r path line; do
    echo "::error file=$path,line=$line::the old app identifier: the app's identifier is org.usevesta.app (packages org.usevesta.*)."
  done <<<"$elsewhere"
  failed=1
fi

if [ -n "$found" ] && [ "$(wc -l <<<"$found")" -gt 1 ]; then
  echo "::error file=$RECORD::$RECORD names the old identifier once, in the sentence that records the change: $(tr '\n' ' ' <<<"$found")"
  failed=1
fi

[ "$failed" -eq 0 ] && echo "No file names the old app identifier."
exit "$failed"
