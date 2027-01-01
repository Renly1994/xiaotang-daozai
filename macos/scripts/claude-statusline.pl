#!/usr/bin/perl
# The only persisted fields are the two quota windows and their local identity.
use strict;
use JSON::PP qw(decode_json encode_json);
use File::Basename qw(dirname basename);
use File::Temp qw(tempfile);

sub number {
    my ($value) = @_;
    # Reject quoted numbers, booleans and nested objects before Perl coerces them.
    return defined($value) && !ref($value) && encode_json([$value]) =~ /^\[-?\d/;
}

sub save_usage {
    my ($limits) = @_;
    my $dir = dirname($0);
    my $identity = "$dir/.claude.json";
    $identity = "$dir.json" if !-f $identity && basename($dir) eq '.claude';
    open my $fh, '<:raw', $identity or return;
    local $/;
    my $raw = <$fh>;
    close $fh;
    $raw =~ s/^\xEF\xBB\xBF//;
    my $user = decode_json($raw)->{oauthAccount};
    my ($owner, $org) = @{$user}{qw(accountUuid organizationUuid)};
    for ($owner, $org) { return unless defined && !ref && length; }
    my $body = encode_json({
        version => 1, account => $owner, organization => $org,
        at => time, rate_limits => $limits,
    });
    my ($file, $tmp) = tempfile('daozai-usage-XXXXXXXX', DIR => $dir, UNLINK => 1);
    print {$file} $body or return;
    close $file or return;
    rename $tmp, "$dir/daozai-usage.json";
}

# Missing or invalid local data must not replace the last valid sample.
local $/;
my $data = eval { decode_json(scalar <STDIN>) };
exit 0 unless ref($data) eq 'HASH';
my @display;
if (ref($data->{model}) eq 'HASH') {
    my $name = $data->{model}{display_name};
    push @display, $name if defined $name && !ref($name) && length $name;
}
my %limits;
if (ref($data->{rate_limits}) eq 'HASH') {
    for my $key (qw(five_hour seven_day)) {
        my $window = $data->{rate_limits}{$key};
        next unless ref($window) eq 'HASH';
        my $used = $window->{used_percentage};
        next unless number($used) && $used >= 0 && $used <= 100;
        $limits{$key} = { used_percentage => $used };
        my $reset = $window->{resets_at};
        $limits{$key}{resets_at} = $reset if number($reset) && $reset > 0 && int($reset) == $reset;
        push @display, ($key eq 'five_hour' ? '5h: ' : '7d: ') . "$used%";
    }
}
eval { save_usage(\%limits) } if %limits;
binmode STDOUT, ':encoding(UTF-8)';
print join(' | ', @display), "\n" if @display;
