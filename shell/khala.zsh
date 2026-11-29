# khala.zsh: zle widgets that put khala-tui's picks into the command line.
#
# khala-tui draws on the terminal and reports the pick on stdout
# (`khala-tui --emit`); these widgets apply it, since only the shell can
# change its own command line and directory:
#
#   Enter      insert the path at the cursor
#   Alt+Enter  cd to the directory (or the file's parent)
#   Ctrl+E     open in $VISUAL / $EDITOR
#
# cd and edit run as if typed, so they land in the history; whatever was on
# the command line comes back afterwards.
#
# Widgets (bind them in .zshrc):
#   khala-pick        search below $PWD
#   khala-pick-roots  search the index_roots from khala's config
#
#     source /path/to/khala.zsh
#     bindkey '\ef' khala-pick
#     bindkey '\eF' khala-pick-roots

: "${KHALA_TUI:=khala-tui}"

# Applies the output of `khala-tui --emit`: a header line, then the payload.
_khala_apply() {
	emulate -L zsh
	local out=$1 kind payload
	kind=${out%%$'\n'*}
	payload=${out#*$'\n'}
	[[ $out == *$'\n'* ]] || payload=''
	case $kind in
	insert | 'insert '<->)
		# "insert N" puts the cursor N characters into the payload
		local -i c=-1
		[[ $kind == 'insert '<-> ]] && c=${kind#insert }
		if (( c >= 0 && c <= $#payload )); then
			LBUFFER+=${payload[1,c]}
			RBUFFER=${payload[c+1,-1]}$RBUFFER
		else
			LBUFFER+=$payload
		fi
		;;
	run)
		zle push-line
		BUFFER=$payload
		zle accept-line
		;;
	esac
}

_khala_pick() {
	emulate -L zsh
	local out
	# stdin from the terminal: a widget's stdin isn't reliably it
	out=$("$KHALA_TUI" --emit "$@" </dev/tty)
	(( $? == 0 )) && [[ -n $out ]] && _khala_apply "$out"
	zle reset-prompt
}

khala-pick() { _khala_pick --root "$PWD" }
khala-pick-roots() { _khala_pick }

if [[ -o zle ]]; then
	zle -N khala-pick
	zle -N khala-pick-roots
fi
