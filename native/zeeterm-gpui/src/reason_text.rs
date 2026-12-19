//! 核心库「会上屏的原因」（`zeeterm_core::error::Reason`）的英文句子：每个 key 一条模板。
//!
//! 中文界面直接用核心库给的中文原文（`Display`），不在这里再抄一份；英文界面按 key 取模板、
//! 把参数填进去。参数里的用户数据（路径、主机名、凭据名）和第三方 / 系统错误原文原样保留。
//! 认不得的 key 或对不上的参数，调用方退回中文原文（见 `error_text`）。

/// key → 英文模板；没有这个 key 返回 `None`。
pub(crate) fn english(key: &str) -> Option<&'static str> {
    Some(match key {
        "store.jump_host_self" => "A host cannot be its own jump host",
        "store.jump_host_not_ssh_in_use" => {
            "This host is used as a jump host by {users}; only SSH hosts can be jump hosts"
        }
        "store.host_type_switch" => {
            "Serial hosts and network hosts (SSH / Telnet) cannot be converted into each other; create a new host instead"
        }
        "store.tags_serialize" => "Failed to serialize the tags: {cause}",
        "store.jump_chain_cycle" => "The jump host chain loops: host id {id} appears twice",
        "store.jump_host_protocol" => {
            "Jump host \"{name}\" is a {protocol} host; jump hosts must be SSH hosts"
        }
        "store.jump_chain_too_deep" => {
            "At most {max} levels of jump hosts are allowed; this host's chain is too deep"
        }
        "store.serial_no_login_info" => "Serial hosts have no network login information",
        "store.identity_is_ai_key" => {
            "This credential is a ZeePilot endpoint API key and cannot be used for a host."
        }
        "store.key_auth_without_identity" => {
            "Host \"{label}\" uses private-key authentication but has no credential selected"
        }
        "store.identity_no_key_path" => "Credential \"{name}\" has no private key file path",
        "store.identity_no_key_content" => "Credential \"{name}\" has no private key content",
        "store.identity_not_key" => {
            "Credential \"{name}\" is not a private key credential and cannot be used for key authentication"
        }
        "store.identity_not_password" => {
            "Credential \"{name}\" is not a password credential and cannot be used for password authentication (its content would be sent to the server as the password)"
        }
        "store.host_name_empty" => "The host's name cannot be empty",
        "input.port_range" => "The port must be between 1 and 65535",
        "input.username_empty" => "The user name cannot be empty",
        "input.address_empty" => "The address cannot be empty",
        "input.address_too_long" => "The address is too long",
        "input.address_bad_whitespace" => {
            "The address cannot contain whitespace or control characters: only a domain name, IPv4 or IPv6 address is allowed"
        }
        "input.address_bad_char" => {
            "The address cannot contain '{ch}': only a domain name, IPv4 or IPv6 address is allowed"
        }
        "store.group_name_empty" => "The group name cannot be empty",
        "store.group_own_parent" => "A group cannot be its own parent",
        "store.group_move_into_child" => "A group cannot be moved under its own sub-group",
        "input.name_too_long_64" => "The name can be at most 64 characters",
        "store.forward_bind_bad" => "Invalid listen address: {value}",
        "store.forward_dest_bad" => "The target address cannot be empty or contain spaces",
        "store.forward_remote_port_taken" => {
            "This host already has a remote forward listening on port {port}"
        }
        "input.unknown_forward_kind" => "Unknown forward type: {value}",
        "input.unknown_auth_method" => "Unknown authentication method: {value}",
        "input.unknown_identity_kind" => "Unknown credential type: {value}",
        "input.unknown_proxy_strategy" => "Unknown proxy strategy: {value}",
        "input.unknown_proxy_kind" => "Unknown proxy type: {value}",
        "input.unknown_protocol" => "Unknown connection protocol: {value}",
        "input.unknown_endpoint_kind" => "Unknown endpoint type: {value}",
        "store.proxy_name_empty" => "The proxy name cannot be empty",
        "store.proxy_address_empty" => "The proxy address cannot be empty",
        "store.proxy_password_not_utf8" => "The decrypted proxy password is not UTF-8: {cause}",
        "quick.no_whitespace" => "The address cannot contain whitespace",
        "quick.ipv6_missing_bracket" => "The IPv6 address is missing the closing bracket ']'",
        "quick.after_bracket" => "Only a port number may follow ']', got '{after}'",
        "quick.ipv6_needs_bracket" => {
            "An IPv6 address must be wrapped in brackets, e.g. root@[::1]:2222"
        }
        "quick.port_twice" => "The port is given twice: use either -p or :port, and only once",
        "quick.unsupported_option" => {
            "The ssh option '{option}' is not supported; quick connect only accepts user@host plus -p port"
        }
        "ai.endpoint_name_bad" => "The endpoint name cannot be empty or longer than 100 characters",
        "ai.endpoint_url_bad" => {
            "The endpoint URL must start with http:// or https:// and cannot contain spaces or control characters"
        }
        "ai.default_model_bad" => "The default model name is invalid",
        "ai.model_name_bad" => "A model name is invalid (too long or contains control characters)",
        "ai.models_too_many" => "Too many manually entered models (at most 200)",
        "ai.overrides_too_many" => "Too many manual capability overrides (at most 200)",
        "ai.override_model_bad" => "A manual capability override has an invalid model name",
        "ai.no_key_only_openai" => "Only OpenAI-compatible endpoints can omit the API key",
        "ai.preset_id_bad" => "The preset ID is invalid",
        "protocol.serial_no_identity" => "Serial hosts cannot use a credential",
        "protocol.serial_no_proxy" => "Serial hosts cannot use a proxy",
        "protocol.serial_no_jump" => "Serial hosts cannot use a jump host",
        "protocol.password_only" => {
            "A {protocol} host only supports password authentication (you can leave the credential empty and be asked when connecting)"
        }
        "protocol.credential_not_password" => {
            "Credential \"{name}\" is not a password credential; a {protocol} host can only use a password credential"
        }
        "protocol.terminal_type_bad" => {
            "The terminal type must be 1-{max} visible ASCII characters (for example {example})"
        }
        "protocol.auto_login_needs_patterns" => {
            "With auto-login on, both the user name prompt and the password prompt need at least one match rule"
        }
        "protocol.auto_login_needs_user" => "With auto-login on, the user name cannot be empty",
        "protocol.serial_device_empty" => {
            if cfg!(windows) {
                "Enter the serial device name (for example COM3)"
            } else {
                "Enter the serial device path (for example /dev/ttyUSB0)"
            }
        }
        "protocol.serial_device_bad" => {
            "The serial device name can be at most {max} characters and cannot contain control characters"
        }
        "protocol.baud_range" => "The baud rate must be between {min} and {max}",
        "protocol.serial_five_two" => "5 data bits cannot be combined with 2 stop bits",
        "protocol.serial_one_half" => "1.5 stop bits can only be combined with 5 data bits",
        "protocol.username_patterns_too_many" => {
            "At most {max} user name prompt patterns are allowed"
        }
        "protocol.username_pattern_bad" => {
            "Each user name prompt pattern can be at most {max} characters and cannot contain control characters"
        }
        "protocol.password_patterns_too_many" => {
            "At most {max} password prompt patterns are allowed"
        }
        "protocol.password_pattern_bad" => {
            "Each password prompt pattern can be at most {max} characters and cannot contain control characters"
        }
        "protocol.x11_ssh_only" => {
            "X11 forwarding is only available for SSH hosts; a {protocol} host cannot enable it"
        }
        "protocol.no_telnet_options" => "A {protocol} host cannot carry Telnet options",
        "protocol.no_serial_options" => "A {protocol} host cannot carry serial options",
        "protocol.jump_must_be_ssh" => {
            "The jump host must be an SSH host, but a {protocol} host is selected"
        }
        "protocol.options_serialize" => "Failed to serialize the protocol options: {cause}",
        "store.identity_name_empty" => "The credential name cannot be empty",
        "store.keyfile_needs_path" => "A private key file credential needs a path",
        "store.identity_kind_change_needs_secret" => {
            "When changing the credential type, enter the password or private key again; the saved content is not carried over to the new type"
        }
        "store.this_identity_no_key_path" => "This credential has no private key file path",
        "store.private_key_file_unreadable" => "Cannot read the private key file {path}: {cause}",
        "store.identity_no_public_key" => {
            "This credential is not a private key, so it has no public key"
        }
        "store.identity_not_imported_key" => {
            "Credential \"{name}\" is not an imported private key and cannot store a passphrase"
        }
        "store.identity_no_key_content_yet" => {
            "This credential has no imported private key content yet; paste the private key before setting a passphrase"
        }
        "store.identity_secret_not_utf8" => "The decrypted credential is not UTF-8: {cause}",
        "store.order_duplicate_id" => "The order list contains id {id} twice",
        "store.order_hosts_same_group" => "Hosts can only be reordered within the same group",
        "store.order_groups_same_parent" => {
            "Groups can only be reordered under the same parent group"
        }
        "store.ssh_user_required" => {
            "An SSH host's user name cannot be empty; fill in the user name first"
        }
        "store.dpapi_protect_failed" => "CryptProtectData failed: {cause}",
        "store.dpapi_unprotect_failed" => "CryptUnprotectData failed: {cause}",
        "store.vault_unavailable" => {
            "The system keyring (or the local key file) cannot be used right now, so saved passwords cannot be encrypted or decrypted: {cause}"
        }
        "store.vault_corrupt" => {
            "The stored password-encryption key or ciphertext is damaged or does not match: {cause}"
        }
        "store.vault_crypto_failed" => "Password encryption failed: {cause}",
        "store.vault_locked" => {
            "The system keyring is locked, or unlocking it was cancelled. ZeeTerm did not switch to a local file, to keep saved passwords protected: {cause}"
        }
        "store.vault_timeout" => {
            "Timed out waiting for the system keyring (it may be waiting for you to enter the unlock password, or not responding)"
        }
        "store.vault_keyring_gone" => {
            "Saved passwords are protected by a key in the system keyring, but the keyring cannot be reached right now (for example over SSH without a desktop session). ZeeTerm did not switch to a local file, so they stay recoverable: {cause}"
        }
        "store.vault_key_missing" if cfg!(target_os = "macos") => {
            "ZeeTerm's key is not in the macOS Keychain (the data folder may have been copied to another Mac, the user may have changed, or the keychain was reset), so saved passwords cannot be decrypted. ZeeTerm did not create a new key on its own; you can reset the saved passwords in Settings if you want to start over"
        }
        "store.vault_key_missing" => {
            "The system keyring is available, but ZeeTerm's key is not in it (the desktop environment or user may have changed, or the keyring was reset), so saved passwords cannot be decrypted. ZeeTerm did not create a new key on its own; you can reset the saved passwords in Settings if you want to start over"
        }
        "store.vault_key_file_invalid" => {
            "The local key file {file} is damaged (it must be exactly {len} bytes). ZeeTerm did not recreate it, because that would make saved passwords unrecoverable"
        }
        "store.data_too_long" => "The data is too long: {len} bytes",
        "store.no_saved_password" => "This host has no saved password",
        "store.key_login_no_password" => {
            "This host uses key authentication, so there is no password to copy"
        }
        "store.agent_login_no_password" => {
            "This host logs in with the SSH agent, so there is no password to copy"
        }
        "hint.ipv6_egress" => {
            "The target is an IPv6 address, and the proxy or jump host may have no IPv6 egress: enter the target's IPv4 address or a domain name instead, or relay through a jump host that has IPv6"
        }
        "keygen.generate_failed" => "Failed to generate the key: {cause}",
        "keygen.export_public_failed" => "Failed to export the public key: {cause}",
        "keygen.encrypt_failed" => "Failed to encrypt the private key: {cause}",
        "keygen.export_private_failed" => "Failed to export the private key: {cause}",
        "ssh.private_key_unreadable" => {
            "Cannot read this private key (wrong passphrase, or not a supported private key format): {cause}"
        }
        "keygen.public_key_format_bad" => "The public key format is invalid",
        "keygen.install_not_confirmed" => {
            "The server did not confirm that the public key was installed (not a POSIX shell, or no permission to write ~/.ssh)"
        }
        "ssh.key_passphrase_still_wrong" => {
            "Still cannot open the private key with this passphrase: {cause}"
        }
        "ssh.agent_unreachable" => {
            "Could not connect to the OpenSSH agent named pipe or to Pageant"
        }
        "ssh.agent_list_failed" => "Failed to list the keys in the agent: {cause}",
        "ssh.agent_timeout" => "The ssh-agent did not respond within {seconds} seconds",
        "ssh.answer_count_mismatch" => {
            "The number of answers ({answers}) does not match the number of prompts ({prompts})"
        }
        "forward.local_port_in_use" => "Local port {port} is already in use by another program",
        "forward.local_port_denied" => "No permission to listen on local port {port}",
        "forward.local_listen_failed" => "Failed to listen on {host}:{port}: {cause}",
        "ssh.connection_lost" => "The SSH connection was lost",
        "known_hosts.mkdir_failed" => "Failed to create the folder: {cause}",
        "known_hosts.open_failed" => "Failed to open known_hosts: {cause}",
        "known_hosts.write_failed" => "Failed to write known_hosts: {cause}",
        "known_hosts.flush_failed" => "Failed to flush known_hosts: {cause}",
        "known_hosts.read_failed" => "Failed to read known_hosts: {cause}",
        "known_hosts.unreadable" => {
            "Cannot read {path}: {cause}. Setup cannot confirm whether this host's fingerprint is registered or revoked, so the connection was refused; check this file's permissions and try again"
        }
        "ssh.jump_tcp_forwarding_prohibited" => {
            "The server prohibits TCP forwarding (administratively prohibited), so it cannot be used as a jump host"
        }
        "ssh.jump_cannot_reach_target" => {
            "The jump host cannot reach the target address (connect failed)"
        }
        "ssh.chain_empty" => "The connection chain needs at least one hop",
        "ssh.tcp_forwarding_prohibited" => {
            "The server prohibits TCP forwarding (AllowTcpForwarding no)"
        }
        "ssh.server_cannot_reach" => "The server cannot reach {host}:{port} (connect failed)",
        "ssh.remote_listen_denied" => {
            "The server refused to listen on {host}:{port} (the port is in use, or the server has forwarding turned off)"
        }
        "ssh.connection_closed" => "The connection is closed",
        "ssh.sftp_subsystem_timeout" => "Timed out waiting for the sftp subsystem's reply",
        "ssh.exec_failed" => "Failed to run the command: {cause}",
        "ssh.exec_nonzero" => "The command exited with a non-zero status: {stderr}",
        "ssh.exec_output_too_large" => {
            "The command's {stream} output exceeded {limit} bytes; reading was stopped and the channel closed"
        }
        "ssh.exec_cancelled" => "Cancelled; the command was not sent",
        "ssh.remote_port_claimed" => {
            "A remote forward on this connection is already listening on port {port}"
        }
        "shell.pty_request_failed" => "Failed to request a PTY: {cause}",
        "shell.request_failed" => "Failed to request a shell: {cause}",
        "shell.refused" => "The server refused to open a shell",
        "shell.too_many_messages" => {
            "The server sent too many messages before replying (while waiting for the reply to the {what} request, more than {max})"
        }
        "shell.too_much_data" => {
            "The server sent too much data before replying (while waiting for the reply to the {what} request, more than {max} bytes)"
        }
        "shell.closed_while_opening" => {
            "The server closed the connection while the terminal was being opened (while waiting for the reply to the {what} request)"
        }
        "shell.reply_timeout" => {
            "Timed out waiting for the server's reply to the {what} request ({seconds}s)"
        }
        "shell.write_failed" => "Failed to write to the shell: {cause}",
        "shell.resize_failed" => "Failed to resize the window: {cause}",
        "shell.eof_failed" => "Failed to send EOF: {cause}",
        "shell.close_failed" => "Failed to close the shell: {cause}",
        "proxy.handshake_timeout" => "The handshake took longer than {seconds} seconds",
        "proxy.target_empty" => "The target host is empty",
        "proxy.target_bad_ipv6" => {
            "The target host \"{host}\" is not a valid IPv6 address, and SOCKS5 cannot carry an address with a zone id"
        }
        "proxy.target_bad_char" => {
            "The target host \"{host}\" contains whitespace or control characters and cannot be put into a CONNECT request"
        }
        "proxy.target_brackets" => "The brackets in the target host \"{host}\" are not paired",
        "proxy.socks_unreachable" => "Cannot reach the proxy server",
        "proxy.socks_password_rejected" => {
            "The proxy did not accept the user name or password (sub-negotiation returned {code})"
        }
        "proxy.socks_no_auth_method" => {
            "The proxy does not accept the authentication methods we offer"
        }
        "proxy.socks_auth_required" => "The proxy requires authentication",
        "proxy.socks_connection_refused" => "The proxy refused this target (connection refused)",
        "proxy.socks_host_unreachable" => "The proxy says the target host is unreachable",
        "proxy.socks_network_unreachable" => "The proxy says the network is unreachable",
        "proxy.socks_ruleset" => "The proxy's rules do not allow connecting to this target",
        "proxy.socks_command_unsupported" => "The proxy does not support CONNECT",
        "proxy.socks_address_type" => "The proxy does not support this address type",
        "proxy.other" => "{cause}",
        "proxy.http_connect_send_failed" => "Failed to send the CONNECT request: {cause}",
        "proxy.http_auth_bad" => {
            "The proxy requires authentication ({status}): the user name or password is wrong"
        }
        "proxy.http_auth_needed" => {
            "The proxy requires authentication ({status}): this proxy needs a user name and password"
        }
        "proxy.http_status" => "The proxy returned {status}",
        "proxy.http_head_too_long" => "The proxy's response header is too long",
        "proxy.http_read_failed" => "Failed to read the proxy's response: {cause}",
        "proxy.http_closed_empty" => "The proxy closed the connection without sending anything",
        "lock.on_start_needs_password" => {
            "Set a lock screen password first, then turn on \"Lock on start\""
        }
        "ai.preset_no_endpoint" => "The preset has no endpoint address",
        "ai.endpoint_address_rejected" => "The endpoint address is not acceptable: {cause}",
        "x11.display_bad_text" => {
            "The display address contains whitespace or control characters, or is too long"
        }
        "x11.display_unix_socket" => {
            "Windows has no Unix sockets; write an address like localhost:0"
        }
        "x11.display_socket_path" => {
            "Writing a socket path directly is not supported; use an address like :0 or localhost:0"
        }
        "x11.display_format" => {
            "The display address {spec} is not valid; it should look like localhost:0 or :0"
        }
        "x11.display_number" => "The display number in the display address {spec} is not a number",
        "x11.screen_number" => "The screen number in the display address {spec} is not a number",
        "x11.port_range" => "The port in the display address {spec} is out of range",
        "cmd.nested_too_deep" => "The command is nested too deeply to confirm it is safe",
        "cmd.fork_bomb" => "A fork bomb pattern was detected",
        "cmd.unpaired_substitution" => {
            "The command has an unpaired construct ($() or backticks) and cannot be parsed"
        }
        "cmd.unpaired_quotes" => "The command has unpaired quotes and cannot be parsed",
        "cmd.sudoers_file" => "The command touches the sudo authorization files",
        "cmd.sysrq_trigger" => "It triggers SysRq and may crash the system outright",
        "cmd.find_delete" => "find -delete deletes the matched files directly",
        "cmd.find_exec" => "find -exec runs delete or overwrite style commands in bulk",
        "cmd.shred" => "shred irrecoverably overwrites file or device contents",
        "cmd.truncate" => "truncate cuts or rewrites file contents",
        "cmd.mkfs" => "It formats a filesystem",
        "cmd.write_block_device" => "It writes straight to a block device and may destroy data",
        "cmd.wipefs" => "It erases filesystem signatures",
        "cmd.partition_write" => "It writes the partition table",
        "cmd.power" => "A shutdown / reboot command",
        "cmd.runlevel" => "It switches to a power-off / reboot / single-user runlevel",
        "cmd.ssh_service" => "It affects the SSH service and may lock you out",
        "cmd.chmod_system" => "It changes the permissions of a system path and may lock you out",
        "cmd.chown_system" => "It changes the owner of a system path and may lock you out",
        "cmd.userdel" => "Deleting a system account breaks services or locks logins outright",
        "cmd.passwd_clear" => "It clears or locks a system account's password and may lock you out",
        "cmd.account_lock" => "It locks a system account and may lock you out",
        "cmd.visudo" => "It edits the sudo authorization files",
        "cmd.firewall_flush" => "It flushes the firewall rules",
        "cmd.firewall_default_deny" => {
            "It sets the firewall default policy to deny and may lock you out"
        }
        "cmd.firewall_disable" => "It turns the firewall off",
        "cmd.network_down" => "It brings a network interface down and may lock you out",
        "cmd.eval" => "eval parses dynamic content again",
        "cmd.kill_init" => "Killing init (PID 1) or all processes crashes the system",
        "cmd.killall5" => "killall5 kills every process and crashes the system",
        "cmd.kill_critical" => "It killed a critical system process and may lock you out",
        "cmd.crontab_remove" => "crontab -r wipes the current user's scheduled jobs",
        "cmd.kernel_panic" => {
            "It changes kernel panic / SysRq behavior and may crash the system outright"
        }
        "cmd.swapoff_all" => "Turning off all swap affects system stability",
        "cmd.umount_system" => "Unmounting a system path breaks the running system",
        "cmd.move_system" => "It moves a system path",
        "cmd.python_inline" => "Python runs inline code with -c, which cannot be analysed reliably",
        "cmd.perl_inline" => "Perl runs inline code with -e, which cannot be analysed reliably",
        "cmd.ruby_inline" => "Ruby runs inline code with -e, which cannot be analysed reliably",
        "cmd.node_inline" => "Node runs inline code with -e/-p, which cannot be analysed reliably",
        "cmd.php_inline" => "PHP runs inline code with -r, which cannot be analysed reliably",
        "cmd.lua_inline" => "Lua runs inline code with -e, which cannot be analysed reliably",
        "cmd.awk_system" => "awk calls system(), which cannot be analysed reliably",
        "cmd.interactive_shell" => {
            "It started an interactive shell or an unknown script, which should not happen in the tool bridge"
        }
        "cmd.rm_no_target" => {
            "Recursive forced delete with no target; the impact cannot be determined"
        }
        "cmd.rm_system" => "Recursive forced delete would hit system paths or wildcards",
        "cmd.privilege_no_command" => "The privilege command is not followed by a command to run",
        "cmd.su" => "su switches to another user, so the execution environment is not controlled",
        "cmd.redirect_block_device" => "The redirect writes to a block device and may destroy data",
        "cmd.redirect_system_file" => "The redirect overwrites files under a system path",
        "cmd.sensitive_account_db" => {
            "It reads an account database such as shadow / gshadow, or one that is not recognised; the output may contain password hashes"
        }
        "cmd.sensitive_environment" => {
            "It may print environment variables or a service's environment settings, which often hold keys and tokens"
        }
        "cmd.sensitive_history" => {
            "It reads the shell command history, which often contains passwords and tokens typed on the command line"
        }
        "cmd.sensitive_recursive_search" => {
            "It searches recursively through a directory tree that holds private keys, credentials or password files"
        }
        "sftp.limited" => "Exceeded a server limit: {message}",
        "sftp.unexpected_packet" => "SFTP protocol error (received an unexpected reply)",
        "sftp.request_timeout" => {
            "The server did not respond for {secs} seconds (SFTP request timed out)"
        }
        "sftp.realpath_empty" => "realpath returned no path",
        "sftp.readlink_empty" => "readlink returned no target",
        "sftp.posix_rename_reply" => "posix-rename received an unexpected reply",
        "sftp.copy_data_reply" => "copy-data received an unexpected reply",
        "sftp.copy_peer_closed" => {
            "The connection holding the copy source has been closed; reopen that tab and try again"
        }
        "sftp.exists_not_dir" => "{path} already exists but is not a directory",
        "sftp.task_symlink" => "The symlink resolution task crashed: {cause}",
        "sftp.task_name_check" => "The file name check task crashed: {cause}",
        "sftp.task_write" => "The write task crashed: {cause}",
        "sftp.task_read" => "The read task crashed: {cause}",
        "sftp.task_local_read" => "The local read task failed to run: {cause}",
        "sftp.task_local_write" => "The local write task failed to run: {cause}",
        "sftp.task_local_finish" => "The local finishing task failed to run: {cause}",
        "sftp.task_local_sync" => "The local flush task failed to run: {cause}",
        "sftp.read_offset_mismatch" => {
            "Read back at the wrong offset: expected {expected}, got {got}"
        }
        "sftp.source_ended_early" => "The source file ended early (read {read} of {total})",
        "sftp.owner_would_change" => "The owner would change from {from} to {to}",
        "sftp.name_empty" => "The name cannot be empty",
        "sftp.name_dots" => "The name cannot be . or ..",
        "sftp.name_unusable" => "\"{name}\" cannot be used as a file name: {fixes}",
        "sftp.download_no_name" => {
            "{path} has no usable file name, so it cannot be downloaded locally"
        }
        "sftp.target_outside" => {
            "Target path {target} is not inside the chosen directory {root}; refused"
        }
        "sftp.copy_into_self" => {
            "Cannot copy folder {source} into itself or one of its subfolders (the target's real location is {real_target})"
        }
        "sftp.copy_unsure" => {
            "Cannot confirm the target is outside the source folder (could not resolve the real location of {path}: {cause}); nothing was copied"
        }
        "sftp.copy_too_deep" => {
            "Folders are nested more than {max} levels deep; copying stopped (a symlink or alias may form a loop): {path}"
        }
        "sftp.copy_target_is_dir" => {
            "The target is a folder and cannot be overwritten with a file: {target}"
        }
        "sftp.copy_merge_needs_policy" => {
            "The target folder already exists; decide how to handle same-name files before merging: {target}"
        }
        "sftp.copy_target_is_file" => {
            "The target is a file and cannot be overwritten with a folder: {target}"
        }
        "sftp.copy_size_mismatch" => {
            "The sizes differ after copying (source {expected} bytes, copy {bytes} bytes): {target}"
        }
        "sftp.copy_verify_too_deep" => {
            "Folders are nested more than {max} levels deep; cannot confirm the copy is complete: {dir}"
        }
        "sftp.copy_verify_too_many" => {
            "More than {max} entries; cannot confirm the copy is complete: {root}"
        }
        "sftp.replace_exists_check" => "Failed to check whether {to} exists: {cause}",
        "sftp.replace_rename" => "Rename failed: {cause}",
        "sftp.replace_aside_lost" => {
            "The connection had a problem while moving the original file aside: {cause} (the original may still be at {to}, or already at {backup})"
        }
        "sftp.replace_aside_failed" => {
            "Failed to move the original file to the backup name {backup}; the original is untouched: {cause}"
        }
        "sftp.replace_in_lost" => {
            "The connection had a problem while renaming the new content to {to}: {cause} (the original is at the backup name {backup}; the new content is at {from} or already at {to})"
        }
        "sftp.replace_in_restored" => {
            "Failed to rename the new content to {to}; the original file has been restored: {cause}"
        }
        "sftp.replace_in_restore_failed" => {
            "Failed to rename the new content to {to}: {cause}; restoring the original from {backup} also failed: {restore}"
        }
        "xfer.note_empty_dir" => "Empty directory {dir} will be created too",
        "xfer.note_skipped_link" => "Skipped symlink / directory junction: {path}",
        "xfer.note_file_count" => "{count} files in total",
        "xfer.note_skipped_symlink" => "Skipped symlink: {path}",
        "xfer.note_skipped_non_utf8" => {
            "Skipped {path}: its name is not UTF-8, so it cannot be read by its original name"
        }
        "xfer.note_renamed" => "{remote} → {local} ({fixes})",
        "xfer.dir_needs_recursive" => "This is a directory: either tick recursive or choose a file",
        "xfer.symlink_no_relay" => {
            "Symlinks cannot be copied through the relay (they would be copied as the content they point to, which differs from cp -a)"
        }
        "xfer.unsafe_entry_name" => {
            "The server reported an entry name that is not a plain file name (\"{name}\" in {dir}); nothing was copied"
        }
        "xfer.note_no_resume_point" => "{target} has no confirmed resume point; starting over",
        "xfer.note_cannot_truncate" => {
            "The temporary file of {target} cannot be truncated back to the resume point; starting over"
        }
        "xfer.note_resume_mismatch" => "The resume point of {target} does not match; starting over",
        "xfer.note_target_appeared" => {
            "{target} was created by another program during the transfer; re-confirming how to handle it"
        }
        "xfer.note_reconnect" => "Connection lost (retry {attempt}): {cause}",
        "xfer.note_skip_existing" => "Target already exists; skipping {path}",
        "xfer.note_cannot_resume" => {
            "{path} cannot be resumed (the target is not smaller than the source); overwriting instead"
        }
        "xfer.note_renamed_to" => "Target already exists; renamed to {renamed}",
        "xfer.tree_too_deep" => {
            "Folders are nested more than {max} levels deep; refusing to expand them: {dir}"
        }
        "sftp.dir_too_many_entries" => {
            "The directory has more than {max} entries and cannot be listed in full: {path}"
        }
        "sftp.dir_paging_runaway" => {
            "The server kept returning directory pages ({pages} so far) and the listing never finished: {path}"
        }
        "sftp.remove_tree_too_deep" => {
            "Folders are nested more than {max} levels deep; refusing to delete them: {path}"
        }
        "sftp.remove_tree_unsafe_name" => {
            "The server reported an entry name that is not a plain file name (\"{name}\" in {dir}); deletion was stopped"
        }
        "sftp.wrapped" => "{cause}",
        "archive.name_taken" => {
            "The archive name for \"{base}\" is still taken after trying up to (1000); nothing was compressed"
        }
        "archive.nothing_selected" => "No entries were selected to compress",
        "archive.bad_name" => {
            "\"{name}\" is not a valid name in the current directory; nothing was compressed"
        }
        "archive.dir_not_absolute" => {
            "The current directory is not an absolute path; nothing was compressed"
        }
        "archive.compress_timeout" => {
            "Compression timed out without finishing (the server may still be compressing)"
        }
        "archive.no_output" => "Compression did not produce an archive file",
        "archive.output_missing" => {
            "The compression command finished, but the archive cannot be found: {cause}"
        }
        "archive.rename_failed" => {
            "The archive could not be renamed to its final name \"{name}\": {cause}"
        }
        "archive.unknown_format" => {
            "Unrecognized archive type (supported: .tar.gz .tgz .tar .tar.xz .txz .tar.bz2 .tbz2 .zip)"
        }
        "archive.dest_is_file" => {
            "The extraction target \"{name}\" already exists, but it is a file, not a folder"
        }
        "archive.path_not_absolute" => "The path is not absolute; nothing was extracted",
        "archive.read_failed" => "Cannot read the archive: {cause}",
        "archive.is_folder" => "This is a folder, not an archive",
        "archive.inspect_timeout" => "Checking the archive timed out",
        "archive.command_missing" => "The {command} command was not found on the server",
        "archive.list_failed_code" => "Cannot read the archive (exit code {code}): {stderr}",
        "archive.list_failed" => "Cannot read the archive: {stderr}",
        "archive.too_many_entries" => {
            "The archive has too many entries to check each one for safety; extraction was refused"
        }
        "archive.extract_timeout" => {
            "Extraction timed out without finishing (the server may still be extracting)"
        }
        "archive.extract_warning" => "Warnings during extraction",
        "archive.extract_warning_detail" => "Warnings during extraction: {tail}",
        "archive.extract_failed" => "Extraction failed (exit code {code}): {stderr}",
        "archive.extract_failed_no_code" => "Extraction failed (no exit code): {stderr}",
        "archive.extract_no_exit" => {
            "The extraction command returned no exit code, so it is unknown whether it succeeded"
        }
        "archive.compress_failed" => "Compression failed (exit code {code}): {stderr}",
        "archive.compress_no_exit" => {
            "The compression command returned no exit code, so it is unknown whether it succeeded"
        }
        "archive.files_changed" => {
            "Some files changed while being archived; the archive holds what was read at that moment"
        }
        "archive.changed_after_check" => {
            "The archive changed after it was checked; please start again"
        }
        "archive.dest_changed" => {
            "The target folder changed after it was checked; please start again"
        }
        "archive.extract_rename_failed" => {
            "Extraction finished, but the temporary folder could not be renamed to \"{name}\": {cause}"
        }
        "archive.exec_failed" => "Cannot run the command on the server: {cause}",
        "sftp.cp_exec_unavailable" => "Cannot run commands on the server: {cause}",
        "sftp.cp_timeout" => {
            "The copy on the server timed out without finishing (it may still be copying on the server)"
        }
        "sftp.cp_not_found" => "The cp command was not found on the server",
        "sftp.cp_failed" => "cp on the server failed (exit code {code}): {stderr}",
        "sftp.cp_no_exit" => {
            "cp on the server returned no exit code, so it is unknown whether the copy succeeded"
        }
        "sftp.cp_read_source" => "Cannot read the source: {cause}",
        "sftp.cp_stat_target" => "Cannot inspect the target: {cause}",
        "sftp.cp_target_is_dir_merge" => {
            "The target already exists and is a folder; merging needs copy-data or the local relay"
        }
        "sftp.cp_tree_size_mismatch" => {
            "The sizes differ after copying on the server (source {src_files} files / {src_bytes} bytes, copy {dst_files} files / {dst_bytes} bytes)"
        }
        "sftp.cp_verify_failed" => "Failed to verify the sizes: {cause}",
        "sftp.cp_file_size_mismatch" => {
            "The sizes differ after copying on the server (source {expected} bytes, copy {bytes} bytes)"
        }
        "sftp.cp_verify_copy_failed" => "Failed to verify the size of the copy: {cause}",
        "sftp.name_bad" => "The name cannot contain /, and cannot be . or ..",
        "sync.storage_cause" => "{cause}",
        "sync.pkg_base64" => "The package has a field that is not valid base64",
        "sync.pkg_kdf_range" => {
            "The key derivation parameters are out of range (memory_kib={memory}, iterations={iterations}, parallelism={parallelism})"
        }
        "sync.argon2_params" => "Invalid Argon2 parameters: {cause}",
        "sync.argon2_failed" => "Argon2 key derivation failed: {cause}",
        "sync.encrypt_failed" => "Encryption failed",
        "sync.random_unavailable" => "The system random number generator is unavailable: {cause}",
        "sync.pkg_not_encrypted" => "Not a valid encrypted package: {cause}",
        "sync.pkg_not_sync" => "Not a ZeeTerm sync package (format={format})",
        "sync.pkg_salt_nonce" => "The salt or nonce has the wrong length",
        "github.api_no_host" => "The GitHub API address has no host name",
        "github.api_extras" => {
            "The GitHub API address cannot contain a query string, fragment or credentials"
        }
        "github.token_empty" => "Enter a GitHub token",
        "github.token_bad_chars" => {
            "The token contains invalid characters (spaces, line breaks or invisible characters); copy it again"
        }
        "github.api_http" => {
            "The GitHub API address is http://, so the token would be sent in plain text; confirm first to use it"
        }
        "github.gist_id_empty" => "Enter a Gist ID, or let ZeeTerm create one",
        "github.gist_id_bad_long" => {
            "The Gist ID is invalid (letters and digits only; copy the last part of the Gist address)"
        }
        "github.no_raw_url" => "The content was truncated, but GitHub did not give a raw_url",
        "github.raw_url_bad" => "The raw_url from GitHub is invalid",
        "github.raw_url_not_http" => "The raw_url from GitHub is not an http(s) address",
        "github.no_version" => "GitHub did not return the Gist's version information",
        "github.no_new_gist_id" => "GitHub did not return the ID of the new Gist",
        "github.gist_id_bad" => "The Gist ID is invalid",
        "github.no_user" => "GitHub did not return user information",
        "github.not_utf8" => "The sync package is not UTF-8 text",
        "github.bad_gist" => "The Gist returned by GitHub has the wrong format",
        "github.bad_json" => "The content returned by GitHub is not valid JSON",
        "github.gist_not_found" => {
            "Cannot find this Gist: the ID is wrong, or this token cannot see it"
        }
        "github.raw_404" => "Failed to read the full content: raw_url returned 404",
        "github.user_not_found" => "GitHub cannot find this user (is the API address right?)",
        "github.token_expired" => {
            "The GitHub token is no longer valid; enter it again (it may have expired, been revoked or been typed wrong)"
        }
        "github.write_denied" => {
            "Write failed: this Gist does not belong to the token's user, or the token has no Gist write permission"
        }
        "github.create_denied" => {
            "Create failed: the token has no permission to create Gists (classic tokens need the gist scope; fine-grained tokens need Gists read/write)"
        }
        "github.delete_failed" => {
            "Delete failed: this Gist was not found, or it does not belong to the token's user"
        }
        "github.forbidden" => {
            "GitHub refused the request: the token has no Gist permission (classic tokens need the gist scope; fine-grained tokens need Gists read/write), or the token's organization restricts it"
        }
        "github.rejected_422" => "GitHub rejected the request content (422): {message}",
        "github.status" => "GitHub returned {code}",
        "github.api_url_bad" => "The GitHub API address is invalid: {cause}",
        "github.api_scheme" => "The GitHub API address only supports http(s), got {scheme}://",
        "github.gist_too_big" => {
            "The sync file in the Gist is too large (over {mib} MiB); it does not look like a ZeeTerm sync package and was not downloaded"
        }
        "github.incomplete" => {
            "The content read is incomplete (expected {size} bytes, got {got} bytes); try again later"
        }
        "github.too_many_files" => {
            "This Gist has too many files (the API only returns the first 300), so the sync file cannot be found; use another Gist"
        }
        "net.proxy_auth" => {
            "The proxy requires authentication, or the proxy user name / password is wrong (check Connections → Default proxy)"
        }
        "net.server_returned" => "The server returned {code}",
        "net.server_returned_code" => "The server returned {status} ({code})",
        "net.connect_failed" => {
            "Cannot reach the storage service (the network is down or the proxy is unavailable): {cause}"
        }
        "net.request_failed" => "Request failed: {cause}",
        "net.proxy_invalid" => "Invalid proxy settings: {cause}",
        "net.client_build" => "Failed to create the HTTP client: {cause}",
        "s3.endpoint_bad" => "The S3 Endpoint is invalid: {cause}",
        "s3.endpoint_scheme" => "The S3 Endpoint only supports http(s), got {scheme}://",
        "s3.endpoint_no_host" => "The S3 Endpoint has no host name",
        "s3.bucket_bad" => "The bucket name is invalid",
        "s3.url_failed" => "Failed to build the S3 address: {cause}",
        "s3.region_empty" => "The Region cannot be empty",
        "s3.keys_empty" => "The Access Key and Secret cannot be empty",
        "s3.no_bucket_read" => "S3 read failed: the bucket does not exist",
        "s3.failed" => "S3 {action} failed: {reason}",
        "s3.signature" => {
            "The signature is wrong (the Secret, Region or address style may be wrong)"
        }
        "s3.no_access_key" => "The Access Key does not exist",
        "s3.no_bucket" => "The bucket does not exist",
        "s3.denied" => {
            "Permission denied (this is also returned when the object does not exist and the bucket gives no list permission)"
        }
        "s3.region_wrong" => "The Region or Endpoint is wrong",
        "s3.auth_failed" => "Authentication failed",
        "webdav.url_bad" => "The WebDAV address is invalid: {cause}",
        "webdav.http" => {
            "The WebDAV address is http://, so the password would be sent in plain text; confirm first to use it"
        }
        "webdav.scheme" => "The WebDAV address only supports http(s), got {scheme}://",
        "webdav.no_host" => "The WebDAV address has no host name",
        "webdav.url_invalid" => "The WebDAV address is invalid",
        "webdav.failed" => "WebDAV {action} failed: {reason}",
        "webdav.unauthorized" => "Wrong user name or password",
        "webdav.forbidden" => "Permission denied",
        "webdav.not_found" => "The address does not exist",
        "webdav.method_not_allowed" => {
            "The server does not allow this operation (the address may not be WebDAV)"
        }
        "webdav.insufficient" => "The server is out of space",
        "webdav.locked" => "The file is locked by the server",
        "onedrive.denied" => {
            "OneDrive refused the request (no permission). The authorization may have been revoked; sign in again"
        }
        "onedrive.not_found" => "OneDrive {action} failed: the app folder or file was not found",
        "onedrive.locked" => "OneDrive {action} failed: the file is locked; try again later",
        "onedrive.full" => "OneDrive is out of space (507); free up OneDrive space and try again",
        "onedrive.download_rejected" => {
            "The OneDrive temporary download link was rejected (HTTP {status}) even after renewal. Try again later or check your network proxy"
        }
        "onedrive.upload_rejected" => {
            "The OneDrive upload address rejected the upload (HTTP {status}). It will be retried automatically; there is no need to sign in again"
        }
        "onedrive.status" => "OneDrive returned {code}",
        "onedrive.failed_code" => "OneDrive {action} failed: the server returned {status}{detail}",
        "onedrive.too_big" => {
            "The sync file on OneDrive is over the 64 MiB limit; it does not look like a ZeeTerm sync package and was not downloaded"
        }
        "onedrive.empty_package" => "The sync package is empty; nothing was uploaded",
        "onedrive.reauth" => "OneDrive sign-in is no longer valid; please sign in again",
        "onedrive.no_refresh" => {
            "Microsoft did not return a refresh token (the offline_access permission is required), so the sign-in cannot be kept long term"
        }
        "onedrive.no_access_token" => "The Microsoft response has no access token",
        "onedrive.rejected" => "Microsoft rejected the request: {detail}",
        "onedrive.no_upload_url" => "OneDrive did not return an upload address",
        "onedrive.upload_url_bad" => "The upload address returned by OneDrive is invalid",
        "onedrive.upload_not_https" => "The upload address returned by OneDrive is not https",
        "backup.too_many" => "Too many backups were made within the same second",
        "backup.path_bad" => "The backup path is invalid",
        "backup.not_backup" => "This is not a ZeeTerm backup file",
        "backup.outside_dir" => "The backup file is not in the backup folder",
        "target.id_bad" => "The backup target ID is invalid",
        "target.exists" => "This backup target already exists",
        "target.none" => "There is no such backup target",
        "target.no_backup_yet" => "There is no backup on this backup target yet",
        "conflict.encoding" => "The conflict record's encoding is damaged",
        "conflict.not_utf8" => "The conflict record is not UTF-8",
        "conflict.gone" => "This conflict no longer exists",
        "conflict.no_other" => "This conflict has no other version to use",
        "conflict.host_gone" => "This host no longer exists",
        "conflict.group_gone" => "This group no longer exists",
        "conflict.identity_gone" => "This credential no longer exists",
        "conflict.proxy_gone" => "This proxy no longer exists",
        "conflict.endpoint_gone" => "This ZeePilot endpoint no longer exists",
        "service.settings_damaged" => "The sync settings saved on this computer are damaged",
        "service.password_damaged" => "The master password saved on this computer is damaged",
        "service.no_cloud_data" => "There is no sync data in the cloud yet; sync once first",
        "service.cloud_changed" => {
            "The cloud was just changed by another computer; sync once before changing the master password"
        }
        "target.login_first" => "Sign in to OneDrive first, then save this backup target",
        "target.max" => "At most {max} cloud backup targets are allowed",
        "service.master_short" => "The master password must be at least {min} characters",
        "service.new_master_short" => "The new master password must be at least {min} characters",
        "backup.password_short" => "The backup password must be at least {min} characters",
        "target.timeout" => {
            "It did not finish within {minutes} minutes, so this attempt was abandoned"
        }
        "x11.send_failed" => "Failed to send the request: {cause}",
        "x11.no_free_display" => "No free display number was found",
        "x11.random_unavailable" => "The system random number generator is unavailable",
        "x11.write_auth_failed" => "Failed to write the authorization file: {cause}",
        "x11.vcxsrv_exited" => "VcXsrv exited right after starting",
        "x11.vcxsrv_not_listening" => "VcXsrv did not start listening within 10 seconds",
        "x11.non_ascii_path" => {
            "The data folder path contains non-ASCII characters, so VcXsrv cannot read the authorization file and the system gave no short path name. Point ZEETERM_DATA_DIR at an ASCII-only path, or choose a custom display in settings"
        }
        "x11.custom_display_bad" => {
            "The display address specified in settings is unusable: {cause}"
        }
        "x11.session_display_bad" => {
            "The DISPLAY environment variable of this session is unusable: {cause}"
        }
        "x11.prepare_task_failed" => {
            "The task that prepares the local X server ended abnormally: {cause}"
        }
        "x11.max_registrations" => {
            "This connection already has {max} terminals using X11 forwarding"
        }
        "x11.cookie_unique_failed" => "Failed to generate a unique random cookie",
        "x11.wait_failed" => "{cause}",
        "conntest.jump_forward" => "Jump host forwarding failed: {reason}",
        "conntest.labeled" => "{label}: {inner}",
        "conntest.jump_timeout" => {
            "Connecting to {host} through the jump host got no response within {seconds} seconds"
        }
        "conntest.wrapped" => "{cause}",
        "conntest.proxy_failed" => "Proxy failed ({proxy}): {detail}",
        "conntest.proxy_dns" => "Proxy failed: cannot resolve the proxy address {host}",
        "conntest.proxy_timeout" => {
            "Proxy failed: connecting to the proxy {host}:{port} got no response within {seconds} seconds"
        }
        "conntest.proxy_connect" => {
            "Proxy failed: cannot connect to the proxy {host}:{port} ({io_reason})"
        }
        "conntest.dns" => {
            "Name resolution failed: {host} (check that the address is right and the local DNS works)"
        }
        "conntest.timeout" => {
            "Connection timed out: {host}:{port} did not respond within {seconds} seconds"
        }
        "conntest.refused" => {
            "Connection refused: nothing is listening on {host}:{port}, or a firewall rejected it"
        }
        "conntest.connect_failed" => "Cannot connect to {host}:{port} ({io_reason})",
        "conntest.connect_other" => "Cannot establish the connection: {cause}",
        "conntest.key_changed" => {
            "The host key does not match the saved one: saved {stored}, received {presented} (recorded in {stored_in})"
        }
        "conntest.key_revoked" => {
            "The host key is marked as revoked (@revoked): recorded {stored}, received {presented}"
        }
        "conntest.key_rejected" => "The host key was rejected (fingerprint {fingerprint})",
        "conntest.key_rekey" => {
            "The host key changed during the handshake: first {first}, now {again}"
        }
        "conntest.auth_failed" => "Authentication failed: wrong user name or password",
        "conntest.auth_all" => {
            "Authentication failed: tried {tried}; the server also supports {remaining}"
        }
        "conntest.auth_timeout" => "Authentication timed out (at most {seconds}s per step)",
        "conntest.key_load" => "Failed to read the private key: {detail}",
        "conntest.agent" => "ssh-agent is unavailable: {detail}",
        "conntest.rsa_sha1" => {
            "The server only accepts SHA-1 ssh-rsa signatures: use an Ed25519 / ECDSA key, or turn on legacy algorithm support"
        }
        "conntest.need_password" => {
            "Authentication failed: a password is needed but none was entered (Test Connection does not prompt)"
        }
        "conntest.need_passphrase" => {
            "Authentication failed: the private key has a passphrase but none is available (Test Connection does not prompt)"
        }
        "conntest.need_interactive" => {
            "The server asks for interactive verification (for example a one-time code), which Test Connection cannot answer for you; the server itself is reachable"
        }
        "conntest.auth_rejected_then_prompt" => {
            "Authentication failed: the credential configured for this host was not accepted by the server (or could not be read), and the server then asked for a different one; Test Connection does not prompt"
        }
        "conntest.cancelled" => "Cancelled",
        "conntest.no_algo" => {
            "Cannot negotiate a common {kind} algorithm with the server (for older servers, try legacy algorithm support)"
        }
        "conntest.handshake_timeout" => "The SSH handshake did not finish within {seconds} seconds",
        "conntest.disconnected" => {
            "The server disconnected during the handshake (the service on this address / port may not be SSH)"
        }
        "conntest.handshake_other" => "SSH handshake failed: {cause}",
        "conntest.ok" => "Connection and login verified in {elapsed} ms",
        "conntest.ok_version" => "Connection and login verified in {elapsed} ms, server {version}",
        "conntest.partial_unconfirmed" => {
            "Network and SSH response check passed; the login will be verified on the first normal connection"
        }
        "conntest.partial_unconfirmed_jump" => {
            "{label}: reachable, later hops were not tested (its identity is not confirmed yet; the login will be verified on the first normal connection)"
        }
        "conntest.partial_other_types" => {
            "Network and SSH response check passed, but the server presented a key type different from the saved ones; the login needs to be checked on a normal connection"
        }
        "conntest.partial_other_types_jump" => {
            "{label}: reachable, later hops were not tested (it presented a key type different from the saved ones; the login needs to be checked on a normal connection)"
        }
        "conntest.partial_interactive" => {
            "Network, SSH response and server identity checks passed; the login needs interactive verification (Test Connection does not prompt)"
        }
        "conntest.partial_interactive_jump" => {
            "{label}: reachable and identity verified, later hops were not tested (its login needs interactive verification, and Test Connection does not prompt)"
        }
        "conntest.tcp_data" => {
            "Connected in {elapsed} ms (TCP is reachable, no login attempted; the peer responded)"
        }
        "conntest.tcp_silent" => {
            "Connected in {elapsed} ms (TCP is reachable, no login attempted; the peer sent nothing for 2 seconds, which is common for Telnet devices)"
        }
        "conntest.tcp_closed" => {
            "Connected in {elapsed} ms (TCP is reachable, no login attempted; but the peer closed the connection right away)"
        }
        "conntest.serial_ok" => {
            "Serial port {device} can be opened (closed again right away), took {elapsed} ms"
        }
        "conntest.cancelled_test" => "Test cancelled",
        "conntest.timeout_stage" => {
            "The connection test did not finish within {seconds} seconds (stuck at: {stage})"
        }
        "conntest.no_target" => "There is no target to connect to",
        "conntest.no_jump" => "There is no jump host",
        "conntest.reset_after" => "The connection was reset by the peer right after connecting",
        "conntest.read_failed" => "Reading failed after connecting: {cause}",
        "sync.record_no_uid" => "The {entity} record has no uid",
        "sync.host_protocol_unknown" => {
            "Host \"{name}\" uses protocol \"{protocol}\", which this version does not recognize; please update ZeeTerm first"
        }
        "sync.host_options_bad" => "The protocol options of host \"{name}\" have the wrong format",
        "sync.endpoint_kind_unknown" => {
            "ZeePilot endpoint \"{name}\" uses type \"{kind}\", which this version does not recognize; please update ZeeTerm first"
        }
        "sync.endpoint_options_bad" => {
            "The options of ZeePilot endpoint \"{name}\" have the wrong format"
        }
        "sync.host_value_unknown" => {
            "Host \"{name}\" has a {field} value \"{value}\" that this version does not recognize; please update ZeeTerm first"
        }
        "sync.record_kind_unknown" => {
            "The {entity} \"{name}\" uses type \"{kind}\", which this version does not recognize; please update ZeeTerm first"
        }
        "sync.endpoint_invalid" => {
            "The name or address of ZeePilot endpoint \"{name}\" is not valid"
        }
        "agent.workspace_create" => "failed to create workspace directory for {agent}: {err}",
        "agent.config_dir_create" => "failed to create config directory for {agent}: {err}",
        "agent.mcp_config_write" => "failed to write MCP configuration for {agent}: {err}",
        "agent.allocate_port" => "failed to allocate a local port for {agent}: {err}",
        "agent.local_addr_failed" => "failed to read the local listen address for {agent}: {err}",
        "agent.spawn_failed" => "failed to launch {agent}: {err}",
        "agent.no_stdout_pipe" => "could not open stdout pipe for {agent}",
        "agent.ready_timeout" => "{agent} did not report ready within {secs} seconds",
        "agent.exited_early" => "{agent} exited before reporting ready",
        "agent.read_stdout_failed" => "failed to read stdout from {agent}: {err}",
        "agent.opencode_unsupported_major" => {
            "Detected opencode {version}, but ZeeTerm currently supports opencode 1.x and 2.x only; newer major versions are not yet supported"
        }
        "agent.opencode_tool_gate_unavailable" => {
            "could not fetch the tool list from opencode (/experimental/tool/ids), so local tool restrictions cannot be confirmed and startup was stopped. This usually means the opencode version changed its API; try a verified version (1.19.x) or report this issue"
        }
        "agent.opencode_v2_mcp_verify_failed" => {
            "Could not verify opencode's MCP server status ({detail}); startup was refused to protect the local machine"
        }
        "agent.opencode_v2_unsafe_mcp" => {
            "Detected non-ZeeTerm MCP server(s) in opencode ({names}); startup was refused to protect the local machine"
        }
        "agent.opencode_v2_agent_verify_failed" => {
            "Could not verify opencode's restricted agent permissions ({detail}); startup was refused to protect the local machine"
        }
        "agent.opencode_v2_unsafe_plugin" => {
            "Detected external plugin(s) in opencode ({names}); startup was refused to protect the local machine"
        }
        "agent.opencode_v2_saved_permissions" => {
            "Detected {count} saved permission rule(s) in opencode; startup was refused to protect the local machine"
        }
        "agent.opencode_v2_tool_verify_failed" => {
            "Could not verify opencode's effective tool list (verification endpoint unavailable or schema changed: {detail}); refused to avoid exposing local tools"
        }
        "agent.opencode_v2_unsafe_tools" => {
            "Detected non-ZeeTerm tool(s) exposed by opencode ({tools}); refused to protect the local machine"
        }
        "agent.opencode_v2_security_blocked" => {
            "Security block: opencode triggered an unauthorized permission request or non-ZeeTerm tool call ({detail}); rejected and aborted this turn"
        }
        "agent.session_create_failed" => "failed to create {agent} session: {err}",
        "agent.session_create_http" => "failed to create {agent} session: HTTP {status}",
        "agent.session_parse_failed" => "failed to parse {agent} session response: {err}",
        "agent.session_missing_id" => "{agent} session response is missing an id",
        "agent.codex_version_too_old" => {
            "Codex version is too old ({found}): version {min} or newer is required; please run `codex update` first"
        }
        "agent.codex_init_failed" => "{cause}",
        "agent.codex_local_tools_refusal" => {
            "could not confirm that Codex's local tools are disabled, so startup was stopped: {cause}"
        }
        "agent.codex_features_probe_empty" => {
            "`codex features list` failed or returned empty output"
        }
        "agent.codex_features_mismatch" => {
            "none of the expected core features matched ({expected}) - Codex may have renamed its features"
        }
        "agent.codex_config_not_file" => {
            "{path} is not a regular file, so user-configured MCP servers cannot be verified and Codex will not be started"
        }
        "agent.codex_config_stat_failed" => {
            "{path}: {err} - user-configured MCP servers cannot be verified, so Codex will not be started"
        }
        "agent.codex_config_unreadable" => {
            "cannot read {path}, so user-configured MCP servers cannot be verified and Codex will not be started"
        }
        "agent.codex_mcp_status_timeout" => "timed out waiting for MCP startup status",
        "agent.codex_mcp_list_failed" => "failed to list MCP servers: {cause}",
        "agent.codex_mcp_extra_loaded" => {
            "Codex loaded an MCP server other than ZeeTerm ({name}) and was stopped"
        }
        "agent.codex_mcp_unexpected" => {
            "Codex contains an MCP server that was not disabled ({name}) and was stopped"
        }
        "agent.codex_mcp_disabled_started" => {
            "a disabled MCP server in Codex ({name}) still started, so Codex was stopped"
        }
        "agent.http_request_failed" => "HTTP request failed: {err}",
        "agent.send_http" => "failed to send message: HTTP {status}",
        "agent.abort_http" => "failed to stop turn: HTTP {status}",
        "agent.models_http" => "failed to load model list: HTTP {status}",
        "agent.process_closed" => "{agent} process is closed",
        "agent.event_stream_disconnected" => {
            "{agent} event stream disconnected; start a new conversation"
        }
        "agent.conversation_ended" => "this conversation has already ended",
        "agent.stopped" => "stopped",
        "agent.start_uncertain" => {
            "cannot confirm whether the previous turn started; start a new conversation"
        }
        "agent.stdin_closed" => "{agent} input stream is closed",
        "agent.serialize_failed" => "failed to serialize message: {err}",
        "agent.write_failed" => "write failed: {err}",
        "agent.interrupt_write_failed" => "failed to send interrupt: {err}",
        "agent.rpc_failed" => "{method} failed: {err}",
        "agent.rpc_disconnected" => "{agent} connection closed",
        "agent.rpc_timeout" => "{method} timed out",
        "agent.rpc_missing_id" => "{method} did not return a {field}",
        "agent.scope_bind_after_start" => {
            "tool authorization must be bound before the conversation starts"
        }
        "agent.invalid_model_id" => "invalid model id format: {model} (expected provider/model)",
        "agent.scope_revoked" => {
            "tool authorization for the previous session was revoked; please send again"
        }
        "agent.binary_not_found" => "could not find {agent}",
        _ => return None,
    })
}

/// key → 印尼文模板；没有这个 key 返回 `None`。
pub(crate) fn indonesian(key: &str) -> Option<&'static str> {
    Some(match key {
        "store.jump_host_self" => "Host tidak dapat menjadi jump host bagi dirinya sendiri",
        "store.jump_host_not_ssh_in_use" => {
            "Host ini dipakai sebagai jump host oleh {users}; hanya host SSH yang dapat menjadi jump host"
        }
        "store.host_type_switch" => {
            "Host serial dan host jaringan (SSH / Telnet) tidak dapat diubah satu sama lain; buat host baru saja"
        }
        "store.tags_serialize" => "Gagal menyerialkan tag: {cause}",
        "store.jump_chain_cycle" => "Rantai jump host berputar: id host {id} muncul dua kali",
        "store.jump_host_protocol" => {
            "Jump host \"{name}\" adalah host {protocol}; jump host harus host SSH"
        }
        "store.jump_chain_too_deep" => {
            "Jump host maksimal {max} tingkat yang diizinkan; rantai host ini terlalu dalam"
        }
        "store.serial_no_login_info" => "Host serial tidak memiliki info masuk jaringan",
        "store.identity_is_ai_key" => {
            "Kredensial ini adalah API key endpoint ZeePilot dan tidak dapat dipakai untuk host."
        }
        "store.key_auth_without_identity" => {
            "Host \"{label}\" memakai autentikasi private key tetapi tidak ada kredensial yang dipilih"
        }
        "store.identity_no_key_path" => {
            "Kredensial \"{name}\" tidak memiliki path berkas private key"
        }
        "store.identity_no_key_content" => {
            "Kredensial \"{name}\" tidak memiliki konten private key"
        }
        "store.identity_not_key" => {
            "Kredensial \"{name}\" bukan kredensial private key dan tidak dapat dipakai untuk autentikasi kunci"
        }
        "store.identity_not_password" => {
            "Kredensial \"{name}\" bukan kredensial kata sandi dan tidak dapat dipakai untuk autentikasi kata sandi (isinya akan dikirim ke server sebagai kata sandi)"
        }
        "store.host_name_empty" => "Nama host tidak boleh kosong",
        "input.port_range" => "Port harus antara 1 dan 65535",
        "input.username_empty" => "Nama pengguna tidak boleh kosong",
        "input.address_empty" => "Alamat tidak boleh kosong",
        "input.address_too_long" => "Alamat terlalu panjang",
        "input.address_bad_whitespace" => {
            "Alamat tidak boleh berisi whitespace atau karakter kontrol: hanya nama domain, alamat IPv4, atau IPv6 yang diizinkan"
        }
        "input.address_bad_char" => {
            "Alamat tidak boleh berisi '{ch}': hanya nama domain, alamat IPv4, atau IPv6 yang diizinkan"
        }
        "store.group_name_empty" => "Nama grup tidak boleh kosong",
        "store.group_own_parent" => "Grup tidak dapat menjadi induknya sendiri",
        "store.group_move_into_child" => "Grup tidak dapat dipindahkan ke bawah subgrupnya sendiri",
        "input.name_too_long_64" => "Nama maksimal 64 karakter",
        "store.forward_bind_bad" => "Alamat dengar tidak valid: {value}",
        "store.forward_dest_bad" => "Alamat target tidak boleh kosong atau berisi spasi",
        "store.forward_remote_port_taken" => {
            "Host ini sudah memiliki penerusan remote yang mendengarkan di port {port}"
        }
        "input.unknown_forward_kind" => "Tipe penerusan tidak diketahui: {value}",
        "input.unknown_auth_method" => "Metode autentikasi tidak diketahui: {value}",
        "input.unknown_identity_kind" => "Tipe kredensial tidak diketahui: {value}",
        "input.unknown_proxy_strategy" => "Strategi proksi tidak diketahui: {value}",
        "input.unknown_proxy_kind" => "Tipe proksi tidak diketahui: {value}",
        "input.unknown_protocol" => "Protokol koneksi tidak diketahui: {value}",
        "input.unknown_endpoint_kind" => "Tipe endpoint tidak diketahui: {value}",
        "store.proxy_name_empty" => "Nama proksi tidak boleh kosong",
        "store.proxy_address_empty" => "Alamat proksi tidak boleh kosong",
        "store.proxy_password_not_utf8" => "Kata sandi proksi hasil dekripsi bukan UTF-8: {cause}",
        "quick.no_whitespace" => "Alamat tidak boleh berisi whitespace",
        "quick.ipv6_missing_bracket" => "Alamat IPv6 tidak memiliki tanda kurung tutup ']'",
        "quick.after_bracket" => "Hanya nomor port yang boleh mengikuti ']', diterima '{after}'",
        "quick.ipv6_needs_bracket" => {
            "Alamat IPv6 harus dibungkus tanda kurung, mis. root@[::1]:2222"
        }
        "quick.port_twice" => "Port diberikan dua kali: pakai -p atau :port, dan hanya sekali",
        "quick.unsupported_option" => {
            "Opsi ssh '{option}' tidak didukung; hubungkan cepat hanya menerima user@host plus port -p"
        }
        "ai.endpoint_name_bad" => "Nama endpoint tidak boleh kosong atau lebih dari 100 karakter",
        "ai.endpoint_url_bad" => {
            "URL endpoint harus diawali http:// atau https:// dan tidak boleh berisi spasi atau karakter kontrol"
        }
        "ai.default_model_bad" => "Nama model default tidak valid",
        "ai.model_name_bad" => {
            "Nama model tidak valid (terlalu panjang atau berisi karakter kontrol)"
        }
        "ai.models_too_many" => "Terlalu banyak model yang dimasukkan manual (maksimal 200)",
        "ai.overrides_too_many" => "Terlalu banyak override kemampuan manual (maksimal 200)",
        "ai.override_model_bad" => "Override kemampuan manual memiliki nama model tidak valid",
        "ai.no_key_only_openai" => "Hanya endpoint kompatibel OpenAI yang dapat melewatkan API key",
        "ai.preset_id_bad" => "ID preset tidak valid",
        "protocol.serial_no_identity" => "Host serial tidak dapat memakai kredensial",
        "protocol.serial_no_proxy" => "Host serial tidak dapat memakai proksi",
        "protocol.serial_no_jump" => "Host serial tidak dapat memakai jump host",
        "protocol.password_only" => {
            "Host {protocol} hanya mendukung autentikasi kata sandi (Anda dapat mengosongkan kredensial dan akan ditanya saat terhubung)"
        }
        "protocol.credential_not_password" => {
            "Kredensial \"{name}\" bukan kredensial kata sandi; host {protocol} hanya dapat memakai kredensial kata sandi"
        }
        "protocol.terminal_type_bad" => {
            "Tipe terminal harus 1-{max} karakter ASCII terlihat (misalnya {example})"
        }
        "protocol.auto_login_needs_patterns" => {
            "Dengan auto-login aktif, prompt nama pengguna dan prompt kata sandi masing-masing memerlukan minimal satu aturan cocok"
        }
        "protocol.auto_login_needs_user" => {
            "Dengan auto-login aktif, nama pengguna tidak boleh kosong"
        }
        "protocol.serial_device_empty" => {
            if cfg!(windows) {
                "Masukkan nama perangkat serial (misalnya COM3)"
            } else {
                "Masukkan path perangkat serial (misalnya /dev/ttyUSB0)"
            }
        }
        "protocol.serial_device_bad" => {
            "Nama perangkat serial maksimal {max} karakter dan tidak boleh berisi karakter kontrol"
        }
        "protocol.baud_range" => "Baud rate harus antara {min} dan {max}",
        "protocol.serial_five_two" => "5 bit data tidak dapat digabungkan dengan 2 bit stop",
        "protocol.serial_one_half" => "1.5 bit stop hanya dapat digabungkan dengan 5 bit data",
        "protocol.username_patterns_too_many" => {
            "Pola prompt nama pengguna maksimal {max} yang diizinkan"
        }
        "protocol.username_pattern_bad" => {
            "Tiap pola prompt nama pengguna maksimal {max} karakter dan tidak boleh berisi karakter kontrol"
        }
        "protocol.password_patterns_too_many" => {
            "Pola prompt kata sandi maksimal {max} yang diizinkan"
        }
        "protocol.password_pattern_bad" => {
            "Tiap pola prompt kata sandi maksimal {max} karakter dan tidak boleh berisi karakter kontrol"
        }
        "protocol.x11_ssh_only" => {
            "Penerusan X11 hanya tersedia untuk host SSH; host {protocol} tidak dapat mengaktifkannya"
        }
        "protocol.no_telnet_options" => "Host {protocol} tidak dapat membawa opsi Telnet",
        "protocol.no_serial_options" => "Host {protocol} tidak dapat membawa opsi serial",
        "protocol.jump_must_be_ssh" => {
            "Jump host harus host SSH, tetapi host {protocol} yang dipilih"
        }
        "protocol.options_serialize" => "Gagal menyerialkan opsi protokol: {cause}",
        "store.identity_name_empty" => "Nama kredensial tidak boleh kosong",
        "store.keyfile_needs_path" => "Kredensial berkas private key memerlukan path",
        "store.identity_kind_change_needs_secret" => {
            "Saat mengganti tipe kredensial, masukkan lagi kata sandi atau private key; konten tersimpan tidak dibawa ke tipe baru"
        }
        "store.this_identity_no_key_path" => {
            "Kredensial ini tidak memiliki path berkas private key"
        }
        "store.private_key_file_unreadable" => {
            "Tidak dapat membaca berkas private key {path}: {cause}"
        }
        "store.identity_no_public_key" => {
            "Kredensial ini bukan private key, jadi tidak memiliki kunci publik"
        }
        "store.identity_not_imported_key" => {
            "Kredensial \"{name}\" bukan private key hasil impor dan tidak dapat menyimpan passphrase"
        }
        "store.identity_no_key_content_yet" => {
            "Kredensial ini belum memiliki konten private key hasil impor; tempel private key sebelum mengatur passphrase"
        }
        "store.identity_secret_not_utf8" => "Kredensial hasil dekripsi bukan UTF-8: {cause}",
        "store.order_duplicate_id" => "Daftar urutan berisi id {id} dua kali",
        "store.order_hosts_same_group" => "Host hanya dapat diurutkan ulang dalam grup yang sama",
        "store.order_groups_same_parent" => {
            "Grup hanya dapat diurutkan ulang di bawah grup induk yang sama"
        }
        "store.ssh_user_required" => {
            "Nama pengguna host SSH tidak boleh kosong; isi nama pengguna dulu"
        }
        "store.dpapi_protect_failed" => "CryptProtectData gagal: {cause}",
        "store.dpapi_unprotect_failed" => "CryptUnprotectData gagal: {cause}",
        "store.vault_unavailable" => {
            "Keyring sistem (atau berkas kunci lokal) tidak dapat dipakai sekarang, jadi kata sandi tersimpan tidak dapat dienkripsi atau didekripsi: {cause}"
        }
        "store.vault_corrupt" => {
            "Kunci enkripsi kata sandi tersimpan atau ciphertext rusak atau tidak cocok: {cause}"
        }
        "store.vault_crypto_failed" => "Enkripsi kata sandi gagal: {cause}",
        "store.vault_locked" => {
            "Keyring sistem terkunci, atau pembukaan kuncinya dibatalkan. ZeeTerm tidak beralih ke berkas lokal, agar kata sandi tersimpan tetap terlindungi: {cause}"
        }
        "store.vault_timeout" => {
            "Timeout menunggu keyring sistem (mungkin menunggu Anda memasukkan kata sandi buka kunci, atau tidak merespons)"
        }
        "store.vault_keyring_gone" => {
            "Kata sandi tersimpan dilindungi kunci di keyring sistem, tetapi keyring tidak dapat dicapai sekarang (misalnya lewat SSH tanpa sesi desktop). ZeeTerm tidak beralih ke berkas lokal, jadi tetap dapat dipulihkan: {cause}"
        }
        "store.vault_key_missing" if cfg!(target_os = "macos") => {
            "Kunci ZeeTerm tidak ada di Keychain macOS (folder data mungkin disalin ke Mac lain, pengguna mungkin berubah, atau keychain direset), jadi kata sandi tersimpan tidak dapat didekripsi. ZeeTerm tidak membuat kunci baru sendiri; Anda dapat mengatur ulang kata sandi tersimpan di Pengaturan bila ingin mulai dari awal"
        }
        "store.vault_key_missing" => {
            "Keyring sistem tersedia, tetapi kunci ZeeTerm tidak ada di dalamnya (lingkungan desktop atau pengguna mungkin berubah, atau keyring direset), jadi kata sandi tersimpan tidak dapat didekripsi. ZeeTerm tidak membuat kunci baru sendiri; Anda dapat mengatur ulang kata sandi tersimpan di Pengaturan bila ingin mulai dari awal"
        }
        "store.vault_key_file_invalid" => {
            "Berkas kunci lokal {file} rusak (harus tepat {len} byte). ZeeTerm tidak membuatnya ulang, karena kata sandi tersimpan akan tidak dapat dipulihkan"
        }
        "store.data_too_long" => "Data terlalu panjang: {len} byte",
        "store.no_saved_password" => "Host ini tidak memiliki kata sandi tersimpan",
        "store.key_login_no_password" => {
            "Host ini memakai autentikasi kunci, jadi tidak ada kata sandi untuk disalin"
        }
        "store.agent_login_no_password" => {
            "Host ini masuk dengan SSH agent, jadi tidak ada kata sandi untuk disalin"
        }
        "hint.ipv6_egress" => {
            "Target adalah alamat IPv6, dan proksi atau jump host mungkin tidak punya egress IPv6: masukkan alamat IPv4 target atau nama domain sebagai gantinya, atau teruskan lewat jump host yang punya IPv6"
        }
        "keygen.generate_failed" => "Gagal membuat kunci: {cause}",
        "keygen.export_public_failed" => "Gagal mengekspor kunci publik: {cause}",
        "keygen.encrypt_failed" => "Gagal mengenkripsi private key: {cause}",
        "keygen.export_private_failed" => "Gagal mengekspor private key: {cause}",
        "ssh.private_key_unreadable" => {
            "Tidak dapat membaca private key ini (passphrase salah, atau bukan format private key yang didukung): {cause}"
        }
        "keygen.public_key_format_bad" => "Format kunci publik tidak valid",
        "keygen.install_not_confirmed" => {
            "Server tidak mengonfirmasi kunci publik terpasang (bukan shell POSIX, atau tidak ada izin menulis ~/.ssh)"
        }
        "ssh.key_passphrase_still_wrong" => {
            "Tetap tidak dapat membuka private key dengan passphrase ini: {cause}"
        }
        "ssh.agent_unreachable" => "Tidak dapat terhubung ke named pipe agen OpenSSH atau Pageant",
        "ssh.agent_list_failed" => "Gagal mendaftar kunci dalam agen: {cause}",
        "ssh.agent_timeout" => "ssh-agent tidak merespons dalam {seconds} detik",
        "ssh.answer_count_mismatch" => {
            "Jumlah jawaban ({answers}) tidak cocok dengan jumlah prompt ({prompts})"
        }
        "forward.local_port_in_use" => "Port lokal {port} sudah dipakai program lain",
        "forward.local_port_denied" => "Tidak ada izin mendengarkan di port lokal {port}",
        "forward.local_listen_failed" => "Gagal mendengarkan di {host}:{port}: {cause}",
        "ssh.connection_lost" => "Koneksi SSH hilang",
        "known_hosts.mkdir_failed" => "Gagal membuat folder: {cause}",
        "known_hosts.open_failed" => "Gagal membuka known_hosts: {cause}",
        "known_hosts.write_failed" => "Gagal menulis known_hosts: {cause}",
        "known_hosts.flush_failed" => "Gagal flush known_hosts: {cause}",
        "known_hosts.read_failed" => "Gagal membaca known_hosts: {cause}",
        "known_hosts.unreadable" => {
            "Tidak dapat membaca {path}: {cause}. Setup tidak dapat memastikan apakah sidik jari host ini terdaftar atau dicabut, jadi koneksi ditolak; periksa izin berkas ini dan coba lagi"
        }
        "ssh.jump_tcp_forwarding_prohibited" => {
            "Server melarang penerusan TCP (dilarang administratif), jadi tidak dapat dipakai sebagai jump host"
        }
        "ssh.jump_cannot_reach_target" => {
            "Jump host tidak dapat mencapai alamat target (gagal terhubung)"
        }
        "ssh.chain_empty" => "Rantai koneksi memerlukan minimal satu hop",
        "ssh.tcp_forwarding_prohibited" => "Server melarang penerusan TCP (AllowTcpForwarding no)",
        "ssh.server_cannot_reach" => "Server tidak dapat mencapai {host}:{port} (gagal terhubung)",
        "ssh.remote_listen_denied" => {
            "Server menolak mendengarkan di {host}:{port} (port dipakai, atau server mematikan penerusan)"
        }
        "ssh.connection_closed" => "Koneksi tertutup",
        "ssh.sftp_subsystem_timeout" => "Timeout menunggu balasan subsistem sftp",
        "ssh.exec_failed" => "Gagal menjalankan perintah: {cause}",
        "ssh.exec_nonzero" => "Perintah keluar dengan status bukan nol: {stderr}",
        "ssh.exec_output_too_large" => {
            "Keluaran {stream} perintah melebihi {limit} byte; pembacaan dihentikan dan kanal ditutup"
        }
        "ssh.exec_cancelled" => "Dibatalkan; perintah tidak dikirim",
        "ssh.remote_port_claimed" => {
            "Penerusan remote pada koneksi ini sudah mendengarkan di port {port}"
        }
        "shell.pty_request_failed" => "Gagal meminta PTY: {cause}",
        "shell.request_failed" => "Gagal meminta shell: {cause}",
        "shell.refused" => "Server menolak membuka shell",
        "shell.too_many_messages" => {
            "Server mengirim terlalu banyak pesan sebelum membalas (saat menunggu balasan permintaan {what}, lebih dari {max})"
        }
        "shell.too_much_data" => {
            "Server mengirim terlalu banyak data sebelum membalas (saat menunggu balasan permintaan {what}, lebih dari {max} byte)"
        }
        "shell.closed_while_opening" => {
            "Server menutup koneksi saat terminal dibuka (saat menunggu balasan permintaan {what})"
        }
        "shell.reply_timeout" => {
            "Timeout menunggu balasan server untuk permintaan {what} ({seconds} dtk)"
        }
        "shell.write_failed" => "Gagal menulis ke shell: {cause}",
        "shell.resize_failed" => "Gagal mengubah ukuran jendela: {cause}",
        "shell.eof_failed" => "Gagal mengirim EOF: {cause}",
        "shell.close_failed" => "Gagal menutup shell: {cause}",
        "proxy.handshake_timeout" => "Handshake memakan waktu lebih dari {seconds} detik",
        "proxy.target_empty" => "Host target kosong",
        "proxy.target_bad_ipv6" => {
            "Host target \"{host}\" bukan alamat IPv6 yang valid, dan SOCKS5 tidak dapat membawa alamat dengan zone id"
        }
        "proxy.target_bad_char" => {
            "Host target \"{host}\" berisi whitespace atau karakter kontrol dan tidak dapat dimasukkan ke permintaan CONNECT"
        }
        "proxy.target_brackets" => "Tanda kurung dalam host target \"{host}\" tidak berpasangan",
        "proxy.socks_unreachable" => "Tidak dapat mencapai server proksi",
        "proxy.socks_password_rejected" => {
            "Proksi tidak menerima nama pengguna atau kata sandi (sub-negosiasi mengembalikan {code})"
        }
        "proxy.socks_no_auth_method" => {
            "Proksi tidak menerima metode autentikasi yang kami tawarkan"
        }
        "proxy.socks_auth_required" => "Proksi memerlukan autentikasi",
        "proxy.socks_connection_refused" => "Proksi menolak target ini (koneksi ditolak)",
        "proxy.socks_host_unreachable" => "Proksi menyatakan host target tidak dapat dicapai",
        "proxy.socks_network_unreachable" => "Proksi menyatakan jaringan tidak dapat dicapai",
        "proxy.socks_ruleset" => "Aturan proksi tidak mengizinkan terhubung ke target ini",
        "proxy.socks_command_unsupported" => "Proksi tidak mendukung CONNECT",
        "proxy.socks_address_type" => "Proksi tidak mendukung tipe alamat ini",
        "proxy.other" => "{cause}",
        "proxy.http_connect_send_failed" => "Gagal mengirim permintaan CONNECT: {cause}",
        "proxy.http_auth_bad" => {
            "Proksi memerlukan autentikasi ({status}): nama pengguna atau kata sandi salah"
        }
        "proxy.http_auth_needed" => {
            "Proksi memerlukan autentikasi ({status}): proksi ini memerlukan nama pengguna dan kata sandi"
        }
        "proxy.http_status" => "Proksi mengembalikan {status}",
        "proxy.http_head_too_long" => "Header respons proksi terlalu panjang",
        "proxy.http_read_failed" => "Gagal membaca respons proksi: {cause}",
        "proxy.http_closed_empty" => "Proksi menutup koneksi tanpa mengirim apa pun",
        "lock.on_start_needs_password" => {
            "Atur kata sandi layar kunci dulu, lalu aktifkan \"Kunci saat start\""
        }
        "ai.preset_no_endpoint" => "Preset tidak memiliki alamat endpoint",
        "ai.endpoint_address_rejected" => "Alamat endpoint tidak dapat diterima: {cause}",
        "x11.display_bad_text" => {
            "Alamat display berisi whitespace atau karakter kontrol, atau terlalu panjang"
        }
        "x11.display_unix_socket" => {
            "Windows tidak punya Unix socket; tulis alamat seperti localhost:0"
        }
        "x11.display_socket_path" => {
            "Menulis path socket langsung tidak didukung; pakai alamat seperti :0 atau localhost:0"
        }
        "x11.display_format" => {
            "Alamat display {spec} tidak valid; seharusnya seperti localhost:0 atau :0"
        }
        "x11.display_number" => "Nomor display dalam alamat display {spec} bukan angka",
        "x11.screen_number" => "Nomor layar dalam alamat display {spec} bukan angka",
        "x11.port_range" => "Port dalam alamat display {spec} di luar jangkauan",
        "cmd.nested_too_deep" => "Perintah bersarang terlalu dalam untuk dipastikan aman",
        "cmd.fork_bomb" => "Pola fork bomb terdeteksi",
        "cmd.unpaired_substitution" => {
            "Perintah memiliki konstruksi tidak berpasangan ($() atau backtick) dan tidak dapat diurai"
        }
        "cmd.unpaired_quotes" => {
            "Perintah memiliki tanda kutip tidak berpasangan dan tidak dapat diurai"
        }
        "cmd.sudoers_file" => "Perintah menyentuh berkas otorisasi sudo",
        "cmd.sysrq_trigger" => "Ini memicu SysRq dan dapat membuat sistem crash langsung",
        "cmd.find_delete" => "find -delete menghapus berkas yang cocok secara langsung",
        "cmd.find_exec" => "find -exec menjalankan perintah gaya hapus atau timpa secara massal",
        "cmd.shred" => "shred menimpa isi berkas atau perangkat secara tidak dapat dipulihkan",
        "cmd.truncate" => "truncate memotong atau menulis ulang isi berkas",
        "cmd.mkfs" => "Ini memformat filesystem",
        "cmd.write_block_device" => {
            "Ini menulis langsung ke perangkat blok dan dapat menghancurkan data"
        }
        "cmd.wipefs" => "Ini menghapus tanda tangan filesystem",
        "cmd.partition_write" => "Ini menulis tabel partisi",
        "cmd.power" => "Perintah shutdown / reboot",
        "cmd.runlevel" => "Ini beralih ke runlevel mati / reboot / single-user",
        "cmd.ssh_service" => "Ini memengaruhi layanan SSH dan dapat mengunci Anda keluar",
        "cmd.chmod_system" => "Ini mengubah izin path sistem dan dapat mengunci Anda keluar",
        "cmd.chown_system" => "Ini mengubah pemilik path sistem dan dapat mengunci Anda keluar",
        "cmd.userdel" => "Menghapus akun sistem merusak layanan atau mengunci login sama sekali",
        "cmd.passwd_clear" => {
            "Ini membersihkan atau mengunci kata sandi akun sistem dan dapat mengunci Anda keluar"
        }
        "cmd.account_lock" => "Ini mengunci akun sistem dan dapat mengunci Anda keluar",
        "cmd.visudo" => "Ini mengubah berkas otorisasi sudo",
        "cmd.firewall_flush" => "Ini membuang aturan firewall",
        "cmd.firewall_default_deny" => {
            "Ini mengatur kebijakan default firewall menjadi tolak dan dapat mengunci Anda keluar"
        }
        "cmd.firewall_disable" => "Ini mematikan firewall",
        "cmd.network_down" => "Ini mematikan antarmuka jaringan dan dapat mengunci Anda keluar",
        "cmd.eval" => "eval mengurai konten dinamis lagi",
        "cmd.kill_init" => "Membunuh init (PID 1) atau semua proses membuat sistem crash",
        "cmd.killall5" => "killall5 membunuh semua proses dan membuat sistem crash",
        "cmd.kill_critical" => "Ini membunuh proses sistem kritis dan dapat mengunci Anda keluar",
        "cmd.crontab_remove" => "crontab -r menghapus pekerjaan terjadwal pengguna saat ini",
        "cmd.kernel_panic" => {
            "Ini mengubah perilaku kernel panic / SysRq dan dapat membuat sistem crash langsung"
        }
        "cmd.swapoff_all" => "Mematikan semua swap memengaruhi stabilitas sistem",
        "cmd.umount_system" => "Unmount path sistem merusak sistem yang berjalan",
        "cmd.move_system" => "Ini memindahkan path sistem",
        "cmd.python_inline" => {
            "Python menjalankan kode inline dengan -c, yang tidak dapat dianalisis dengan andal"
        }
        "cmd.perl_inline" => {
            "Perl menjalankan kode inline dengan -e, yang tidak dapat dianalisis dengan andal"
        }
        "cmd.ruby_inline" => {
            "Ruby menjalankan kode inline dengan -e, yang tidak dapat dianalisis dengan andal"
        }
        "cmd.node_inline" => {
            "Node menjalankan kode inline dengan -e/-p, yang tidak dapat dianalisis dengan andal"
        }
        "cmd.php_inline" => {
            "PHP menjalankan kode inline dengan -r, yang tidak dapat dianalisis dengan andal"
        }
        "cmd.lua_inline" => {
            "Lua menjalankan kode inline dengan -e, yang tidak dapat dianalisis dengan andal"
        }
        "cmd.awk_system" => "awk memanggil system(), yang tidak dapat dianalisis dengan andal",
        "cmd.interactive_shell" => {
            "Ini memulai shell interaktif atau skrip tidak dikenal, yang seharusnya tidak terjadi di tool bridge"
        }
        "cmd.rm_no_target" => "Hapus paksa rekursif tanpa target; dampaknya tidak dapat ditentukan",
        "cmd.rm_system" => "Hapus paksa rekursif akan mengenai path sistem atau wildcard",
        "cmd.privilege_no_command" => "Perintah privilege tidak diikuti perintah untuk dijalankan",
        "cmd.su" => "su beralih ke pengguna lain, jadi lingkungan eksekusi tidak terkendali",
        "cmd.redirect_block_device" => {
            "Pengalihan menulis ke perangkat blok dan dapat menghancurkan data"
        }
        "cmd.redirect_system_file" => "Pengalihan menimpa berkas di bawah path sistem",
        "cmd.sensitive_account_db" => {
            "Ini membaca database akun seperti shadow / gshadow, atau yang tidak dikenali; keluarannya mungkin berisi hash kata sandi"
        }
        "cmd.sensitive_environment" => {
            "Ini mungkin mencetak variabel lingkungan atau pengaturan lingkungan layanan, yang sering menyimpan kunci dan token"
        }
        "cmd.sensitive_history" => {
            "Ini membaca riwayat perintah shell, yang sering berisi kata sandi dan token yang diketik di baris perintah"
        }
        "cmd.sensitive_recursive_search" => {
            "Ini mencari rekursif melalui pohon direktori yang menyimpan private key, kredensial, atau berkas kata sandi"
        }
        "sftp.limited" => "Melebihi batas server: {message}",
        "sftp.unexpected_packet" => "Kesalahan protokol SFTP (menerima balasan tak terduga)",
        "sftp.request_timeout" => {
            "Server tidak merespons selama {secs} detik (permintaan SFTP timeout)"
        }
        "sftp.realpath_empty" => "realpath tidak mengembalikan path",
        "sftp.readlink_empty" => "readlink tidak mengembalikan target",
        "sftp.posix_rename_reply" => "posix-rename menerima balasan tak terduga",
        "sftp.copy_data_reply" => "copy-data menerima balasan tak terduga",
        "sftp.copy_peer_closed" => {
            "Koneksi pemegang sumber salin sudah tertutup; buka lagi tab itu dan coba lagi"
        }
        "sftp.exists_not_dir" => "{path} sudah ada tetapi bukan direktori",
        "sftp.task_symlink" => "Tugas resolusi symlink crash: {cause}",
        "sftp.task_name_check" => "Tugas pemeriksaan nama berkas crash: {cause}",
        "sftp.task_write" => "Tugas tulis crash: {cause}",
        "sftp.task_read" => "Tugas baca crash: {cause}",
        "sftp.task_local_read" => "Tugas baca lokal gagal dijalankan: {cause}",
        "sftp.task_local_write" => "Tugas tulis lokal gagal dijalankan: {cause}",
        "sftp.task_local_finish" => "Tugas selesai lokal gagal dijalankan: {cause}",
        "sftp.task_local_sync" => "Tugas flush lokal gagal dijalankan: {cause}",
        "sftp.read_offset_mismatch" => {
            "Dibaca kembali pada offset salah: diharapkan {expected}, diterima {got}"
        }
        "sftp.source_ended_early" => "Berkas sumber berakhir dini (terbaca {read} dari {total})",
        "sftp.owner_would_change" => "Pemilik akan berubah dari {from} ke {to}",
        "sftp.name_empty" => "Nama tidak boleh kosong",
        "sftp.name_dots" => "Nama tidak boleh . atau ..",
        "sftp.name_unusable" => "\"{name}\" tidak dapat dipakai sebagai nama berkas: {fixes}",
        "sftp.download_no_name" => {
            "{path} tidak memiliki nama berkas yang dapat dipakai, jadi tidak dapat diunduh lokal"
        }
        "sftp.target_outside" => {
            "Path target {target} tidak di dalam direktori terpilih {root}; ditolak"
        }
        "sftp.copy_into_self" => {
            "Tidak dapat menyalin folder {source} ke dalam dirinya sendiri atau salah satu subfoldernya (lokasi asli target adalah {real_target})"
        }
        "sftp.copy_unsure" => {
            "Tidak dapat memastikan target di luar folder sumber (tidak dapat menyelesaikan lokasi asli {path}: {cause}); tidak ada yang disalin"
        }
        "sftp.copy_too_deep" => {
            "Folder bersarang lebih dari {max} tingkat; penyalinan berhenti (symlink atau alias mungkin membentuk loop): {path}"
        }
        "sftp.copy_target_is_dir" => {
            "Target adalah folder dan tidak dapat ditimpa berkas: {target}"
        }
        "sftp.copy_merge_needs_policy" => {
            "Folder target sudah ada; putuskan cara menangani berkas senama sebelum menggabung: {target}"
        }
        "sftp.copy_target_is_file" => {
            "Target adalah berkas dan tidak dapat ditimpa folder: {target}"
        }
        "sftp.copy_size_mismatch" => {
            "Ukuran berbeda setelah menyalin (sumber {expected} byte, salinan {bytes} byte): {target}"
        }
        "sftp.copy_verify_too_deep" => {
            "Folder bersarang lebih dari {max} tingkat; tidak dapat memastikan salinan lengkap: {dir}"
        }
        "sftp.copy_verify_too_many" => {
            "Lebih dari {max} entri; tidak dapat memastikan salinan lengkap: {root}"
        }
        "sftp.replace_exists_check" => "Gagal memeriksa apakah {to} ada: {cause}",
        "sftp.replace_rename" => "Ganti nama gagal: {cause}",
        "sftp.replace_aside_lost" => {
            "Koneksi bermasalah saat memindahkan berkas asli ke samping: {cause} (asli mungkin masih di {to}, atau sudah di {backup})"
        }
        "sftp.replace_aside_failed" => {
            "Gagal memindahkan berkas asli ke nama cadangan {backup}; asli tidak tersentuh: {cause}"
        }
        "sftp.replace_in_lost" => {
            "Koneksi bermasalah saat mengganti nama konten baru ke {to}: {cause} (asli ada di nama cadangan {backup}; konten baru ada di {from} atau sudah di {to})"
        }
        "sftp.replace_in_restored" => {
            "Gagal mengganti nama konten baru ke {to}; berkas asli dipulihkan: {cause}"
        }
        "sftp.replace_in_restore_failed" => {
            "Gagal mengganti nama konten baru ke {to}: {cause}; memulihkan asli dari {backup} juga gagal: {restore}"
        }
        "xfer.note_empty_dir" => "Direktori kosong {dir} juga akan dibuat",
        "xfer.note_skipped_link" => "Symlink / junction direktori dilewati: {path}",
        "xfer.note_file_count" => "{count} berkas total",
        "xfer.note_skipped_symlink" => "Symlink dilewati: {path}",
        "xfer.note_skipped_non_utf8" => {
            "Dilewati {path}: namanya bukan UTF-8, jadi tidak dapat dibaca dengan nama aslinya"
        }
        "xfer.note_renamed" => "{remote} → {local} ({fixes})",
        "xfer.dir_needs_recursive" => "Ini direktori: centang rekursif atau pilih berkas",
        "xfer.symlink_no_relay" => {
            "Symlink tidak dapat disalin lewat relay (akan disalin sebagai konten tujuannya, berbeda dari cp -a)"
        }
        "xfer.unsafe_entry_name" => {
            "Server melaporkan nama entri yang bukan nama berkas polos (\"{name}\" di {dir}); tidak ada yang disalin"
        }
        "xfer.note_no_resume_point" => {
            "{target} tidak memiliki titik lanjut terkonfirmasi; mengulang dari awal"
        }
        "xfer.note_cannot_truncate" => {
            "Berkas sementara {target} tidak dapat dipotong kembali ke titik lanjut; mengulang dari awal"
        }
        "xfer.note_resume_mismatch" => "Titik lanjut {target} tidak cocok; mengulang dari awal",
        "xfer.note_target_appeared" => {
            "{target} dibuat program lain selama transfer; mengonfirmasi ulang cara menanganinya"
        }
        "xfer.note_reconnect" => "Koneksi hilang (coba lagi {attempt}): {cause}",
        "xfer.note_skip_existing" => "Target sudah ada; melewati {path}",
        "xfer.note_cannot_resume" => {
            "{path} tidak dapat dilanjutkan (target tidak lebih kecil dari sumber); menimpa sebagai gantinya"
        }
        "xfer.note_renamed_to" => "Target sudah ada; diganti nama ke {renamed}",
        "xfer.tree_too_deep" => {
            "Folder bersarang lebih dari {max} tingkat; menolak memperluasnya: {dir}"
        }
        "sftp.dir_too_many_entries" => {
            "Direktori memiliki lebih dari {max} entri dan tidak dapat didaftar penuh: {path}"
        }
        "sftp.dir_paging_runaway" => {
            "Server terus mengembalikan halaman direktori ({pages} sejauh ini) dan daftar tidak pernah selesai: {path}"
        }
        "sftp.remove_tree_too_deep" => {
            "Folder bersarang lebih dari {max} tingkat; menolak menghapusnya: {path}"
        }
        "sftp.remove_tree_unsafe_name" => {
            "Server melaporkan nama entri yang bukan nama berkas polos (\"{name}\" di {dir}); penghapusan dihentikan"
        }
        "sftp.wrapped" => "{cause}",
        "archive.name_taken" => {
            "Nama arsip untuk \"{base}\" masih terpakai setelah mencoba hingga (1000); tidak ada yang dikompres"
        }
        "archive.nothing_selected" => "Tidak ada entri yang dipilih untuk dikompres",
        "archive.bad_name" => {
            "\"{name}\" bukan nama valid di direktori saat ini; tidak ada yang dikompres"
        }
        "archive.dir_not_absolute" => {
            "Direktori saat ini bukan path absolut; tidak ada yang dikompres"
        }
        "archive.compress_timeout" => {
            "Kompresi timeout tanpa selesai (server mungkin masih mengompres)"
        }
        "archive.no_output" => "Kompresi tidak menghasilkan berkas arsip",
        "archive.output_missing" => {
            "Perintah kompresi selesai, tetapi arsip tidak dapat ditemukan: {cause}"
        }
        "archive.rename_failed" => {
            "Arsip tidak dapat diganti nama ke nama akhirnya \"{name}\": {cause}"
        }
        "archive.unknown_format" => {
            "Tipe arsip tidak dikenal (didukung: .tar.gz .tgz .tar .tar.xz .txz .tar.bz2 .tbz2 .zip)"
        }
        "archive.dest_is_file" => {
            "Target ekstraksi \"{name}\" sudah ada, tetapi berupa berkas, bukan folder"
        }
        "archive.path_not_absolute" => "Path bukan absolut; tidak ada yang diekstrak",
        "archive.read_failed" => "Tidak dapat membaca arsip: {cause}",
        "archive.is_folder" => "Ini folder, bukan arsip",
        "archive.inspect_timeout" => "Memeriksa arsip timeout",
        "archive.command_missing" => "Perintah {command} tidak ditemukan di server",
        "archive.list_failed_code" => "Tidak dapat membaca arsip (kode keluar {code}): {stderr}",
        "archive.list_failed" => "Tidak dapat membaca arsip: {stderr}",
        "archive.too_many_entries" => {
            "Arsip memiliki terlalu banyak entri untuk diperiksa keselamatannya satu per satu; ekstraksi ditolak"
        }
        "archive.extract_timeout" => {
            "Ekstraksi timeout tanpa selesai (server mungkin masih mengekstrak)"
        }
        "archive.extract_warning" => "Peringatan selama ekstraksi",
        "archive.extract_warning_detail" => "Peringatan selama ekstraksi: {tail}",
        "archive.extract_failed" => "Ekstraksi gagal (kode keluar {code}): {stderr}",
        "archive.extract_failed_no_code" => "Ekstraksi gagal (tanpa kode keluar): {stderr}",
        "archive.extract_no_exit" => {
            "Perintah ekstraksi tidak mengembalikan kode keluar, jadi tidak diketahui apakah berhasil"
        }
        "archive.compress_failed" => "Kompresi gagal (kode keluar {code}): {stderr}",
        "archive.compress_no_exit" => {
            "Perintah kompresi tidak mengembalikan kode keluar, jadi tidak diketahui apakah berhasil"
        }
        "archive.files_changed" => {
            "Sebagian berkas berubah saat diarsipkan; arsip berisi yang terbaca saat itu"
        }
        "archive.changed_after_check" => "Arsip berubah setelah diperiksa; mulai lagi",
        "archive.dest_changed" => "Folder target berubah setelah diperiksa; mulai lagi",
        "archive.extract_rename_failed" => {
            "Ekstraksi selesai, tetapi folder sementara tidak dapat diganti nama ke \"{name}\": {cause}"
        }
        "archive.exec_failed" => "Tidak dapat menjalankan perintah di server: {cause}",
        "sftp.cp_exec_unavailable" => "Tidak dapat menjalankan perintah di server: {cause}",
        "sftp.cp_timeout" => {
            "Penyalinan di server timeout tanpa selesai (mungkin masih menyalin di server)"
        }
        "sftp.cp_not_found" => "Perintah cp tidak ditemukan di server",
        "sftp.cp_failed" => "cp di server gagal (kode keluar {code}): {stderr}",
        "sftp.cp_no_exit" => {
            "cp di server tidak mengembalikan kode keluar, jadi tidak diketahui apakah salinan berhasil"
        }
        "sftp.cp_read_source" => "Tidak dapat membaca sumber: {cause}",
        "sftp.cp_stat_target" => "Tidak dapat memeriksa target: {cause}",
        "sftp.cp_target_is_dir_merge" => {
            "Target sudah ada dan berupa folder; penggabungan memerlukan copy-data atau relay lokal"
        }
        "sftp.cp_tree_size_mismatch" => {
            "Ukuran berbeda setelah menyalin di server (sumber {src_files} berkas / {src_bytes} byte, salinan {dst_files} berkas / {dst_bytes} byte)"
        }
        "sftp.cp_verify_failed" => "Gagal memverifikasi ukuran: {cause}",
        "sftp.cp_file_size_mismatch" => {
            "Ukuran berbeda setelah menyalin di server (sumber {expected} byte, salinan {bytes} byte)"
        }
        "sftp.cp_verify_copy_failed" => "Gagal memverifikasi ukuran salinan: {cause}",
        "sftp.name_bad" => "Nama tidak boleh berisi /, dan tidak boleh . atau ..",
        "sync.storage_cause" => "{cause}",
        "sync.pkg_base64" => "Paket memiliki kolom yang bukan base64 valid",
        "sync.pkg_kdf_range" => {
            "Parameter derivasi kunci di luar jangkauan (memory_kib={memory}, iterations={iterations}, parallelism={parallelism})"
        }
        "sync.argon2_params" => "Parameter Argon2 tidak valid: {cause}",
        "sync.argon2_failed" => "Derivasi kunci Argon2 gagal: {cause}",
        "sync.encrypt_failed" => "Enkripsi gagal",
        "sync.random_unavailable" => "Generator angka acak sistem tidak tersedia: {cause}",
        "sync.pkg_not_encrypted" => "Bukan paket terenkripsi yang valid: {cause}",
        "sync.pkg_not_sync" => "Bukan paket sinkronisasi ZeeTerm (format={format})",
        "sync.pkg_salt_nonce" => "Salt atau nonce panjangnya salah",
        "github.api_no_host" => "Alamat API GitHub tidak memiliki nama host",
        "github.api_extras" => {
            "Alamat API GitHub tidak boleh berisi string kueri, fragmen, atau kredensial"
        }
        "github.token_empty" => "Masukkan token GitHub",
        "github.token_bad_chars" => {
            "Token berisi karakter tidak valid (spasi, line break, atau karakter tak terlihat); salin lagi"
        }
        "github.api_http" => {
            "Alamat API GitHub adalah http://, jadi token akan dikirim dalam teks terbuka; konfirmasi dulu untuk memakainya"
        }
        "github.gist_id_empty" => "Masukkan ID Gist, atau biarkan ZeeTerm membuatnya",
        "github.gist_id_bad_long" => {
            "ID Gist tidak valid (hanya huruf dan digit; salin bagian terakhir alamat Gist)"
        }
        "github.no_raw_url" => "Konten terpotong, tetapi GitHub tidak memberikan raw_url",
        "github.raw_url_bad" => "raw_url dari GitHub tidak valid",
        "github.raw_url_not_http" => "raw_url dari GitHub bukan alamat http(s)",
        "github.no_version" => "GitHub tidak mengembalikan info versi Gist",
        "github.no_new_gist_id" => "GitHub tidak mengembalikan ID Gist baru",
        "github.gist_id_bad" => "ID Gist tidak valid",
        "github.no_user" => "GitHub tidak mengembalikan info pengguna",
        "github.not_utf8" => "Paket sinkronisasi bukan teks UTF-8",
        "github.bad_gist" => "Gist yang dikembalikan GitHub formatnya salah",
        "github.bad_json" => "Konten yang dikembalikan GitHub bukan JSON valid",
        "github.gist_not_found" => {
            "Tidak dapat menemukan Gist ini: ID salah, atau token ini tidak dapat melihatnya"
        }
        "github.raw_404" => "Gagal membaca konten penuh: raw_url mengembalikan 404",
        "github.user_not_found" => {
            "GitHub tidak dapat menemukan pengguna ini (apakah alamat API benar?)"
        }
        "github.token_expired" => {
            "Token GitHub tidak lagi valid; masukkan lagi (mungkin kedaluwarsa, dicabut, atau salah ketik)"
        }
        "github.write_denied" => {
            "Tulis gagal: Gist ini bukan milik pengguna token, atau token tidak punya izin tulis Gist"
        }
        "github.create_denied" => {
            "Buat gagal: token tidak punya izin membuat Gist (token klasik memerlukan scope gist; token fine-grained memerlukan Gists read/write)"
        }
        "github.delete_failed" => {
            "Hapus gagal: Gist ini tidak ditemukan, atau bukan milik pengguna token"
        }
        "github.forbidden" => {
            "GitHub menolak permintaan: token tidak punya izin Gist (token klasik memerlukan scope gist; token fine-grained memerlukan Gists read/write), atau organisasi token membatasinya"
        }
        "github.rejected_422" => "GitHub menolak konten permintaan (422): {message}",
        "github.status" => "GitHub mengembalikan {code}",
        "github.api_url_bad" => "Alamat API GitHub tidak valid: {cause}",
        "github.api_scheme" => "Alamat API GitHub hanya mendukung http(s), diterima {scheme}://",
        "github.gist_too_big" => {
            "Berkas sinkronisasi dalam Gist terlalu besar (lebih dari {mib} MiB); tidak tampak seperti paket sinkronisasi ZeeTerm dan tidak diunduh"
        }
        "github.incomplete" => {
            "Konten terbaca tidak lengkap (diharapkan {size} byte, diterima {got} byte); coba lagi nanti"
        }
        "github.too_many_files" => {
            "Gist ini memiliki terlalu banyak berkas (API hanya mengembalikan 300 pertama), jadi berkas sinkronisasi tidak dapat ditemukan; pakai Gist lain"
        }
        "net.proxy_auth" => {
            "Proksi memerlukan autentikasi, atau nama pengguna / kata sandi proksi salah (periksa Koneksi → Proksi default)"
        }
        "net.server_returned" => "Server mengembalikan {code}",
        "net.server_returned_code" => "Server mengembalikan {status} ({code})",
        "net.connect_failed" => {
            "Tidak dapat mencapai layanan penyimpanan (jaringan mati atau proksi tidak tersedia): {cause}"
        }
        "net.request_failed" => "Permintaan gagal: {cause}",
        "net.proxy_invalid" => "Pengaturan proksi tidak valid: {cause}",
        "net.client_build" => "Gagal membuat klien HTTP: {cause}",
        "s3.endpoint_bad" => "S3 Endpoint tidak valid: {cause}",
        "s3.endpoint_scheme" => "S3 Endpoint hanya mendukung http(s), diterima {scheme}://",
        "s3.endpoint_no_host" => "S3 Endpoint tidak memiliki nama host",
        "s3.bucket_bad" => "Nama bucket tidak valid",
        "s3.url_failed" => "Gagal membangun alamat S3: {cause}",
        "s3.region_empty" => "Region tidak boleh kosong",
        "s3.keys_empty" => "Access Key dan Secret tidak boleh kosong",
        "s3.no_bucket_read" => "Baca S3 gagal: bucket tidak ada",
        "s3.failed" => "S3 {action} gagal: {reason}",
        "s3.signature" => "Tanda tangan salah (Secret, Region, atau gaya alamat mungkin salah)",
        "s3.no_access_key" => "Access Key tidak ada",
        "s3.no_bucket" => "Bucket tidak ada",
        "s3.denied" => {
            "Izin ditolak (ini juga dikembalikan bila objek tidak ada dan bucket tidak memberi izin list)"
        }
        "s3.region_wrong" => "Region atau Endpoint salah",
        "s3.auth_failed" => "Autentikasi gagal",
        "webdav.url_bad" => "Alamat WebDAV tidak valid: {cause}",
        "webdav.http" => {
            "Alamat WebDAV adalah http://, jadi kata sandi akan dikirim dalam teks terbuka; konfirmasi dulu untuk memakainya"
        }
        "webdav.scheme" => "Alamat WebDAV hanya mendukung http(s), diterima {scheme}://",
        "webdav.no_host" => "Alamat WebDAV tidak memiliki nama host",
        "webdav.url_invalid" => "Alamat WebDAV tidak valid",
        "webdav.failed" => "WebDAV {action} gagal: {reason}",
        "webdav.unauthorized" => "Nama pengguna atau kata sandi salah",
        "webdav.forbidden" => "Izin ditolak",
        "webdav.not_found" => "Alamat tidak ada",
        "webdav.method_not_allowed" => {
            "Server tidak mengizinkan operasi ini (alamat mungkin bukan WebDAV)"
        }
        "webdav.insufficient" => "Server kehabisan ruang",
        "webdav.locked" => "Berkas dikunci server",
        "onedrive.denied" => {
            "OneDrive menolak permintaan (tanpa izin). Otorisasi mungkin dicabut; masuk lagi"
        }
        "onedrive.not_found" => {
            "OneDrive {action} gagal: folder aplikasi atau berkas tidak ditemukan"
        }
        "onedrive.locked" => "OneDrive {action} gagal: berkas terkunci; coba lagi nanti",
        "onedrive.full" => "OneDrive kehabisan ruang (507); kosongkan ruang OneDrive dan coba lagi",
        "onedrive.download_rejected" => {
            "Tautan unduhan sementara OneDrive ditolak (HTTP {status}) walau sudah diperbarui. Coba lagi nanti atau periksa proksi jaringan Anda"
        }
        "onedrive.upload_rejected" => {
            "Alamat unggah OneDrive menolak unggahan (HTTP {status}). Akan dicoba lagi otomatis; tidak perlu masuk lagi"
        }
        "onedrive.status" => "OneDrive mengembalikan {code}",
        "onedrive.failed_code" => "OneDrive {action} gagal: server mengembalikan {status}{detail}",
        "onedrive.too_big" => {
            "Berkas sinkronisasi di OneDrive melebihi batas 64 MiB; tidak tampak seperti paket sinkronisasi ZeeTerm dan tidak diunduh"
        }
        "onedrive.empty_package" => "Paket sinkronisasi kosong; tidak ada yang diunggah",
        "onedrive.reauth" => "Masuk OneDrive tidak lagi valid; masuk lagi",
        "onedrive.no_refresh" => {
            "Microsoft tidak mengembalikan refresh token (izin offline_access diperlukan), jadi masuk tidak dapat disimpan jangka panjang"
        }
        "onedrive.no_access_token" => "Respons Microsoft tidak memiliki access token",
        "onedrive.rejected" => "Microsoft menolak permintaan: {detail}",
        "onedrive.no_upload_url" => "OneDrive tidak mengembalikan alamat unggah",
        "onedrive.upload_url_bad" => "Alamat unggah yang dikembalikan OneDrive tidak valid",
        "onedrive.upload_not_https" => "Alamat unggah yang dikembalikan OneDrive bukan https",
        "backup.too_many" => "Terlalu banyak cadangan dibuat dalam detik yang sama",
        "backup.path_bad" => "Path cadangan tidak valid",
        "backup.not_backup" => "Ini bukan berkas cadangan ZeeTerm",
        "backup.outside_dir" => "Berkas cadangan tidak ada di folder cadangan",
        "target.id_bad" => "ID target cadangan tidak valid",
        "target.exists" => "Target cadangan ini sudah ada",
        "target.none" => "Tidak ada target cadangan seperti itu",
        "target.no_backup_yet" => "Belum ada cadangan di target cadangan ini",
        "conflict.encoding" => "Encoding catatan konflik rusak",
        "conflict.not_utf8" => "Catatan konflik bukan UTF-8",
        "conflict.gone" => "Konflik ini sudah tidak ada",
        "conflict.no_other" => "Konflik ini tidak memiliki versi lain untuk dipakai",
        "conflict.host_gone" => "Host ini sudah tidak ada",
        "conflict.group_gone" => "Grup ini sudah tidak ada",
        "conflict.identity_gone" => "Kredensial ini sudah tidak ada",
        "conflict.proxy_gone" => "Proksi ini sudah tidak ada",
        "conflict.endpoint_gone" => "Endpoint ZeePilot ini sudah tidak ada",
        "service.settings_damaged" => {
            "Pengaturan sinkronisasi yang tersimpan di komputer ini rusak"
        }
        "service.password_damaged" => "Kata sandi utama yang tersimpan di komputer ini rusak",
        "service.no_cloud_data" => "Belum ada data sinkronisasi di cloud; sinkronkan sekali dulu",
        "service.cloud_changed" => {
            "Cloud baru saja diubah komputer lain; sinkronkan sekali sebelum mengganti kata sandi utama"
        }
        "target.login_first" => "Masuk OneDrive dulu, lalu simpan target cadangan ini",
        "target.max" => "Target cadangan cloud maksimal {max} yang diizinkan",
        "service.master_short" => "Kata sandi utama minimal {min} karakter",
        "service.new_master_short" => "Kata sandi utama baru minimal {min} karakter",
        "backup.password_short" => "Kata sandi cadangan minimal {min} karakter",
        "target.timeout" => "Tidak selesai dalam {minutes} menit, jadi percobaan ini ditinggalkan",
        "x11.send_failed" => "Gagal mengirim permintaan: {cause}",
        "x11.no_free_display" => "Tidak ada nomor display bebas yang ditemukan",
        "x11.random_unavailable" => "Generator angka acak sistem tidak tersedia",
        "x11.write_auth_failed" => "Gagal menulis berkas otorisasi: {cause}",
        "x11.vcxsrv_exited" => "VcXsrv keluar segera setelah dimulai",
        "x11.vcxsrv_not_listening" => "VcXsrv tidak mulai mendengarkan dalam 10 detik",
        "x11.non_ascii_path" => {
            "Path folder data berisi karakter non-ASCII, jadi VcXsrv tidak dapat membaca berkas otorisasi dan sistem tidak memberikan nama path pendek. Arahkan ZEETERM_DATA_DIR ke path khusus ASCII, atau pilih display kustom di pengaturan"
        }
        "x11.custom_display_bad" => {
            "Alamat display yang ditentukan di pengaturan tidak dapat dipakai: {cause}"
        }
        "x11.session_display_bad" => {
            "Variabel lingkungan DISPLAY sesi ini tidak dapat dipakai: {cause}"
        }
        "x11.prepare_task_failed" => "Tugas penyiapan X server lokal berakhir abnormal: {cause}",
        "x11.max_registrations" => {
            "Koneksi ini sudah memiliki {max} terminal memakai penerusan X11"
        }
        "x11.cookie_unique_failed" => "Gagal membuat cookie acak unik",
        "x11.wait_failed" => "{cause}",
        "conntest.jump_forward" => "Penerusan jump host gagal: {reason}",
        "conntest.labeled" => "{label}: {inner}",
        "conntest.jump_timeout" => {
            "Menghubungkan ke {host} lewat jump host tidak dapat respons dalam {seconds} detik"
        }
        "conntest.wrapped" => "{cause}",
        "conntest.proxy_failed" => "Proksi gagal ({proxy}): {detail}",
        "conntest.proxy_dns" => "Proksi gagal: tidak dapat menyelesaikan alamat proksi {host}",
        "conntest.proxy_timeout" => {
            "Proksi gagal: menghubungkan ke proksi {host}:{port} tidak dapat respons dalam {seconds} detik"
        }
        "conntest.proxy_connect" => {
            "Proksi gagal: tidak dapat terhubung ke proksi {host}:{port} ({io_reason})"
        }
        "conntest.dns" => {
            "Resolusi nama gagal: {host} (periksa alamat benar dan DNS lokal bekerja)"
        }
        "conntest.timeout" => {
            "Koneksi timeout: {host}:{port} tidak merespons dalam {seconds} detik"
        }
        "conntest.refused" => {
            "Koneksi ditolak: tidak ada yang mendengarkan di {host}:{port}, atau firewall menolaknya"
        }
        "conntest.connect_failed" => "Tidak dapat terhubung ke {host}:{port} ({io_reason})",
        "conntest.connect_other" => "Tidak dapat membangun koneksi: {cause}",
        "conntest.key_changed" => {
            "Host key tidak cocok dengan yang tersimpan: tersimpan {stored}, diterima {presented} (tercatat di {stored_in})"
        }
        "conntest.key_revoked" => {
            "Host key ditandai dicabut (@revoked): tercatat {stored}, diterima {presented}"
        }
        "conntest.key_rejected" => "Host key ditolak (sidik jari {fingerprint})",
        "conntest.key_rekey" => {
            "Host key berubah selama handshake: pertama {first}, sekarang {again}"
        }
        "conntest.auth_failed" => "Autentikasi gagal: nama pengguna atau kata sandi salah",
        "conntest.auth_all" => {
            "Autentikasi gagal: mencoba {tried}; server juga mendukung {remaining}"
        }
        "conntest.auth_timeout" => "Autentikasi timeout (maksimal {seconds} dtk per langkah)",
        "conntest.key_load" => "Gagal membaca private key: {detail}",
        "conntest.agent" => "ssh-agent tidak tersedia: {detail}",
        "conntest.rsa_sha1" => {
            "Server hanya menerima tanda tangan SHA-1 ssh-rsa: pakai kunci Ed25519 / ECDSA, atau aktifkan dukungan algoritma legacy"
        }
        "conntest.need_password" => {
            "Autentikasi gagal: kata sandi diperlukan tetapi tidak ada yang dimasukkan (Uji Koneksi tidak memprompt)"
        }
        "conntest.need_passphrase" => {
            "Autentikasi gagal: private key memiliki passphrase tetapi tidak ada yang tersedia (Uji Koneksi tidak memprompt)"
        }
        "conntest.need_interactive" => {
            "Server meminta verifikasi interaktif (misalnya kode satu kali), yang tidak dapat dijawab Uji Koneksi untuk Anda; server itu sendiri dapat dicapai"
        }
        "conntest.auth_rejected_then_prompt" => {
            "Autentikasi gagal: kredensial yang dikonfigurasi untuk host ini tidak diterima server (atau tidak dapat dibaca), lalu server meminta yang berbeda; Uji Koneksi tidak memprompt"
        }
        "conntest.cancelled" => "Dibatalkan",
        "conntest.no_algo" => {
            "Tidak dapat menegosiasikan algoritma {kind} yang sama dengan server (untuk server lama, coba dukungan algoritma legacy)"
        }
        "conntest.handshake_timeout" => "Handshake SSH tidak selesai dalam {seconds} detik",
        "conntest.disconnected" => {
            "Server terputus selama handshake (layanan di alamat / port ini mungkin bukan SSH)"
        }
        "conntest.handshake_other" => "Handshake SSH gagal: {cause}",
        "conntest.ok" => "Koneksi dan masuk terverifikasi dalam {elapsed} ms",
        "conntest.ok_version" => {
            "Koneksi dan masuk terverifikasi dalam {elapsed} ms, server {version}"
        }
        "conntest.partial_unconfirmed" => {
            "Pemeriksaan jaringan dan respons SSH lolos; masuk akan diverifikasi pada koneksi normal pertama"
        }
        "conntest.partial_unconfirmed_jump" => {
            "{label}: dapat dicapai, hop berikutnya tidak diuji (identitasnya belum terkonfirmasi; masuk akan diverifikasi pada koneksi normal pertama)"
        }
        "conntest.partial_other_types" => {
            "Pemeriksaan jaringan dan respons SSH lolos, tetapi server menyajikan tipe kunci berbeda dari yang tersimpan; masuk perlu diperiksa pada koneksi normal"
        }
        "conntest.partial_other_types_jump" => {
            "{label}: dapat dicapai, hop berikutnya tidak diuji (menyajikan tipe kunci berbeda dari yang tersimpan; masuk perlu diperiksa pada koneksi normal)"
        }
        "conntest.partial_interactive" => {
            "Pemeriksaan jaringan, respons SSH, dan identitas server lolos; masuk memerlukan verifikasi interaktif (Uji Koneksi tidak memprompt)"
        }
        "conntest.partial_interactive_jump" => {
            "{label}: dapat dicapai dan identitas terverifikasi, hop berikutnya tidak diuji (masuknya memerlukan verifikasi interaktif, dan Uji Koneksi tidak memprompt)"
        }
        "conntest.tcp_data" => {
            "Terhubung dalam {elapsed} ms (TCP dapat dicapai, tanpa upaya masuk; peer merespons)"
        }
        "conntest.tcp_silent" => {
            "Terhubung dalam {elapsed} ms (TCP dapat dicapai, tanpa upaya masuk; peer tidak mengirim apa pun selama 2 detik, umum untuk perangkat Telnet)"
        }
        "conntest.tcp_closed" => {
            "Terhubung dalam {elapsed} ms (TCP dapat dicapai, tanpa upaya masuk; tetapi peer segera menutup koneksi)"
        }
        "conntest.serial_ok" => {
            "Port serial {device} dapat dibuka (ditutup lagi segera), memakan {elapsed} ms"
        }
        "conntest.cancelled_test" => "Uji dibatalkan",
        "conntest.timeout_stage" => {
            "Uji koneksi tidak selesai dalam {seconds} detik (macet di: {stage})"
        }
        "conntest.no_target" => "Tidak ada target untuk dihubungkan",
        "conntest.no_jump" => "Tidak ada jump host",
        "conntest.reset_after" => "Koneksi di-reset peer segera setelah terhubung",
        "conntest.read_failed" => "Membaca gagal setelah terhubung: {cause}",
        "sync.record_no_uid" => "Catatan {entity} tidak memiliki uid",
        "sync.host_protocol_unknown" => {
            "Host \"{name}\" memakai protokol \"{protocol}\", yang versi ini tidak mengenali; perbarui ZeeTerm dulu"
        }
        "sync.host_options_bad" => "Opsi protokol host \"{name}\" formatnya salah",
        "sync.endpoint_kind_unknown" => {
            "Endpoint ZeePilot \"{name}\" memakai tipe \"{kind}\", yang versi ini tidak mengenali; perbarui ZeeTerm dulu"
        }
        "sync.endpoint_options_bad" => "Opsi endpoint ZeePilot \"{name}\" formatnya salah",
        "sync.host_value_unknown" => {
            "Host \"{name}\" memiliki nilai {field} \"{value}\" yang versi ini tidak mengenali; perbarui ZeeTerm dulu"
        }
        "sync.record_kind_unknown" => {
            "{entity} \"{name}\" memakai tipe \"{kind}\", yang versi ini tidak mengenali; perbarui ZeeTerm dulu"
        }
        "sync.endpoint_invalid" => "Nama atau alamat endpoint ZeePilot \"{name}\" tidak valid",
        "agent.workspace_create" => "gagal membuat direktori workspace untuk {agent}: {err}",
        "agent.config_dir_create" => "gagal membuat direktori konfigurasi untuk {agent}: {err}",
        "agent.mcp_config_write" => "gagal menulis konfigurasi MCP untuk {agent}: {err}",
        "agent.allocate_port" => "gagal mengalokasikan port lokal untuk {agent}: {err}",
        "agent.local_addr_failed" => "gagal membaca alamat dengar lokal untuk {agent}: {err}",
        "agent.spawn_failed" => "gagal meluncurkan {agent}: {err}",
        "agent.no_stdout_pipe" => "tidak dapat membuka pipe stdout untuk {agent}",
        "agent.ready_timeout" => "{agent} tidak melaporkan siap dalam {secs} detik",
        "agent.exited_early" => "{agent} keluar sebelum melaporkan siap",
        "agent.read_stdout_failed" => "gagal membaca stdout dari {agent}: {err}",
        "agent.opencode_unsupported_major" => {
            "opencode {version} terdeteksi, tetapi ZeeTerm saat ini hanya mendukung opencode 1.x dan 2.x; versi major lebih baru belum didukung"
        }
        "agent.opencode_tool_gate_unavailable" => {
            "tidak dapat mengambil daftar tool dari opencode (/experimental/tool/ids), jadi batasan tool lokal tidak dapat dikonfirmasi dan startup dihentikan. Ini biasanya berarti versi opencode mengubah API-nya; coba versi terverifikasi (1.19.x) atau laporkan masalah ini"
        }
        "agent.opencode_v2_mcp_verify_failed" => {
            "Tidak dapat memverifikasi status server MCP opencode ({detail}); startup ditolak untuk melindungi mesin lokal"
        }
        "agent.opencode_v2_unsafe_mcp" => {
            "Server MCP non-ZeeTerm terdeteksi di opencode ({names}); startup ditolak untuk melindungi mesin lokal"
        }
        "agent.opencode_v2_agent_verify_failed" => {
            "Tidak dapat memverifikasi izin agen terbatas opencode ({detail}); startup ditolak untuk melindungi mesin lokal"
        }
        "agent.opencode_v2_unsafe_plugin" => {
            "Plugin eksternal terdeteksi di opencode ({names}); startup ditolak untuk melindungi mesin lokal"
        }
        "agent.opencode_v2_saved_permissions" => {
            "{count} aturan izin tersimpan terdeteksi di opencode; startup ditolak untuk melindungi mesin lokal"
        }
        "agent.opencode_v2_tool_verify_failed" => {
            "Tidak dapat memverifikasi daftar tool efektif opencode (endpoint verifikasi tidak tersedia atau skema berubah: {detail}); ditolak agar tool lokal tidak terekspos"
        }
        "agent.opencode_v2_unsafe_tools" => {
            "Tool non-ZeeTerm yang terekspos opencode terdeteksi ({tools}); ditolak untuk melindungi mesin lokal"
        }
        "agent.opencode_v2_security_blocked" => {
            "Blok keamanan: opencode memicu permintaan izin tidak sah atau panggilan tool non-ZeeTerm ({detail}); ditolak dan giliran ini dibatalkan"
        }
        "agent.session_create_failed" => "gagal membuat sesi {agent}: {err}",
        "agent.session_create_http" => "gagal membuat sesi {agent}: HTTP {status}",
        "agent.session_parse_failed" => "gagal mengurai respons sesi {agent}: {err}",
        "agent.session_missing_id" => "Respons sesi {agent} tidak memiliki id",
        "agent.codex_version_too_old" => {
            "Versi Codex terlalu lama ({found}): diperlukan versi {min} atau lebih baru; jalankan `codex update` dulu"
        }
        "agent.codex_init_failed" => "{cause}",
        "agent.codex_local_tools_refusal" => {
            "tidak dapat memastikan tool lokal Codex dinonaktifkan, jadi startup dihentikan: {cause}"
        }
        "agent.codex_features_probe_empty" => {
            "`codex features list` gagal atau mengembalikan keluaran kosong"
        }
        "agent.codex_features_mismatch" => {
            "tidak ada fitur inti yang diharapkan yang cocok ({expected}) - Codex mungkin mengganti nama fiturnya"
        }
        "agent.codex_config_not_file" => {
            "{path} bukan berkas biasa, jadi server MCP konfigurasi pengguna tidak dapat diverifikasi dan Codex tidak akan dimulai"
        }
        "agent.codex_config_stat_failed" => {
            "{path}: {err} - server MCP konfigurasi pengguna tidak dapat diverifikasi, jadi Codex tidak akan dimulai"
        }
        "agent.codex_config_unreadable" => {
            "tidak dapat membaca {path}, jadi server MCP konfigurasi pengguna tidak dapat diverifikasi dan Codex tidak akan dimulai"
        }
        "agent.codex_mcp_status_timeout" => "timeout menunggu status startup MCP",
        "agent.codex_mcp_list_failed" => "gagal mendaftar server MCP: {cause}",
        "agent.codex_mcp_extra_loaded" => {
            "Codex memuat server MCP selain ZeeTerm ({name}) dan dihentikan"
        }
        "agent.codex_mcp_unexpected" => {
            "Codex berisi server MCP yang tidak dinonaktifkan ({name}) dan dihentikan"
        }
        "agent.codex_mcp_disabled_started" => {
            "server MCP yang dinonaktifkan di Codex ({name}) tetap mulai, jadi Codex dihentikan"
        }
        "agent.http_request_failed" => "Permintaan HTTP gagal: {err}",
        "agent.send_http" => "gagal mengirim pesan: HTTP {status}",
        "agent.abort_http" => "gagal menghentikan giliran: HTTP {status}",
        "agent.models_http" => "gagal memuat daftar model: HTTP {status}",
        "agent.process_closed" => "proses {agent} tertutup",
        "agent.event_stream_disconnected" => "stream event {agent} terputus; mulai percakapan baru",
        "agent.conversation_ended" => "percakapan ini sudah berakhir",
        "agent.stopped" => "berhenti",
        "agent.start_uncertain" => {
            "tidak dapat memastikan apakah giliran sebelumnya mulai; mulai percakapan baru"
        }
        "agent.stdin_closed" => "stream input {agent} tertutup",
        "agent.serialize_failed" => "gagal menyerialkan pesan: {err}",
        "agent.write_failed" => "tulis gagal: {err}",
        "agent.interrupt_write_failed" => "gagal mengirim interrupt: {err}",
        "agent.rpc_failed" => "{method} gagal: {err}",
        "agent.rpc_disconnected" => "koneksi {agent} tertutup",
        "agent.rpc_timeout" => "{method} timeout",
        "agent.rpc_missing_id" => "{method} tidak mengembalikan {field}",
        "agent.scope_bind_after_start" => "otorisasi tool harus terikat sebelum percakapan dimulai",
        "agent.invalid_model_id" => {
            "format id model tidak valid: {model} (diharapkan provider/model)"
        }
        "agent.scope_revoked" => "otorisasi tool sesi sebelumnya dicabut; kirim lagi",
        "agent.binary_not_found" => "tidak dapat menemukan {agent}",
        _ => return None,
    })
}

/// 把 key 对应的英文模板填上参数；认不得的 key、对不上的参数返回 `None`（调用方退回中文原文）。
/// 参数里有 `ipv6_hint` 的（目标是 IPv6 地址、代理 / 跳板机连不过去）再补一句出口提示。
pub(crate) fn sentence(key: &str, params: &[(&'static str, String)]) -> Option<String> {
    // `fixes`（本地名字被改的原因们）核心给的是稳定代码，先换成英文说法再填模板。
    let mut expanded;
    let params = if params.iter().any(|(name, _)| {
        matches!(
            *name,
            "fixes" | "action" | "stage" | "io_reason" | "source" | "tried_codes" | "entity_code"
        )
    }) {
        expanded = params.to_vec();
        let agent = expanded
            .iter()
            .find(|(name, _)| *name == "agent")
            .map(|(_, value)| value.clone());
        let key = expanded
            .iter()
            .find(|(name, _)| *name == "key")
            .map(|(_, value)| value.clone());
        let mut extra: Vec<(&'static str, String)> = Vec::new();
        for (name, value) in &mut expanded {
            match *name {
                "fixes" => *value = name_fixes_en(value),
                "action" => *value = action_en(value),
                "stage" => *value = stage_en(value),
                "entity_code" => extra.push((
                    "entity",
                    match value.as_str() {
                        "group" => "group",
                        "host" => "host",
                        "credential" => "credential",
                        "proxy" => "proxy",
                        _ => "ZeePilot endpoint",
                    }
                    .to_owned(),
                )),
                "io_reason" => *value = io_reason_en(value),
                "tried_codes" => extra.push((
                    "tried",
                    crate::error_text::tried_methods_en(value, agent.as_deref(), key.as_deref()),
                )),
                _ => {}
            }
        }
        if let Some((_, source)) = expanded.iter().find(|(name, _)| *name == "source") {
            let path = expanded
                .iter()
                .find(|(name, _)| *name == "source_path")
                .map(|(_, value)| value.as_str())
                .unwrap_or_default();
            extra.push((
                "stored_in",
                if source == "system" {
                    format!("the system file {path} (read-only for us)")
                } else {
                    "ZeeTerm's own known_hosts".to_owned()
                },
            ));
        }
        if let Some((_, codes)) = expanded.iter().find(|(name, _)| *name == "remaining_codes") {
            extra.push(("remaining", crate::error_text::offered_methods_en(codes)));
        }
        // 展开出来的值要盖掉同名的原参数（`fill` 取第一个同名的）。
        for (name, value) in extra {
            match expanded.iter_mut().find(|(key, _)| *key == name) {
                Some(slot) => slot.1 = value,
                None => expanded.push((name, value)),
            }
        }
        expanded.as_slice()
    } else {
        params
    };
    let mut text = crate::error_text::fill(english(key)?, params)?;
    let stdout_tail = params
        .iter()
        .find(|(name, _)| *name == "stdout_tail")
        .map(|(_, value)| value.as_str());
    let stderr_tail = params
        .iter()
        .find(|(name, _)| *name == "stderr_tail")
        .map(|(_, value)| value.as_str());
    match (stdout_tail, stderr_tail) {
        (Some(stdout), Some(stderr)) => {
            if !text.ends_with('.') {
                text.push('.');
            }
            text.push_str(&format!(" Last stdout: {stdout}. Last stderr: {stderr}"));
        }
        (Some(stdout), None) => {
            if !text.ends_with('.') {
                text.push('.');
            }
            text.push_str(&format!(" Last output: {stdout}"));
        }
        (None, Some(stderr)) => {
            if !text.ends_with('.') {
                text.push('.');
            }
            text.push_str(&format!(" Last stderr: {stderr}"));
        }
        (None, None) => {}
    }
    if params
        .iter()
        .any(|(name, value)| *name == "ipv6_hint" && value == "1")
    {
        text.push_str(". ");
        text.push_str(english("hint.ipv6_egress")?);
    }
    Some(text)
}

pub(crate) fn sentence_id(key: &str, params: &[(&'static str, String)]) -> Option<String> {
    // `fixes`（本地名字被改的原因们）核心给的是稳定代码，先换成英文说法再填模板。
    let mut expanded;
    let params = if params.iter().any(|(name, _)| {
        matches!(
            *name,
            "fixes" | "action" | "stage" | "io_reason" | "source" | "tried_codes" | "entity_code"
        )
    }) {
        expanded = params.to_vec();
        let agent = expanded
            .iter()
            .find(|(name, _)| *name == "agent")
            .map(|(_, value)| value.clone());
        let key = expanded
            .iter()
            .find(|(name, _)| *name == "key")
            .map(|(_, value)| value.clone());
        let mut extra: Vec<(&'static str, String)> = Vec::new();
        for (name, value) in &mut expanded {
            match *name {
                "fixes" => *value = name_fixes_id(value),
                "action" => *value = action_id(value),
                "stage" => *value = stage_id(value),
                "entity_code" => extra.push((
                    "entity",
                    match value.as_str() {
                        "group" => "grup",
                        "host" => "host",
                        "credential" => "kredensial",
                        "proxy" => "proksi",
                        _ => "endpoint ZeePilot",
                    }
                    .to_owned(),
                )),
                "io_reason" => *value = io_reason_id(value),
                "tried_codes" => extra.push((
                    "tried",
                    crate::error_text::tried_methods_id(value, agent.as_deref(), key.as_deref()),
                )),
                _ => {}
            }
        }
        if let Some((_, source)) = expanded.iter().find(|(name, _)| *name == "source") {
            let path = expanded
                .iter()
                .find(|(name, _)| *name == "source_path")
                .map(|(_, value)| value.as_str())
                .unwrap_or_default();
            extra.push((
                "stored_in",
                if source == "system" {
                    format!("berkas sistem {path} (read-only untuk kami)")
                } else {
                    "known_hosts ZeeTerm sendiri".to_owned()
                },
            ));
        }
        if let Some((_, codes)) = expanded.iter().find(|(name, _)| *name == "remaining_codes") {
            extra.push(("remaining", crate::error_text::offered_methods_id(codes)));
        }
        // 展开出来的值要盖掉同名的原参数（`fill` 取第一个同名的）。
        for (name, value) in extra {
            match expanded.iter_mut().find(|(key, _)| *key == name) {
                Some(slot) => slot.1 = value,
                None => expanded.push((name, value)),
            }
        }
        expanded.as_slice()
    } else {
        params
    };
    let mut text = crate::error_text::fill(indonesian(key)?, params)?;
    let stdout_tail = params
        .iter()
        .find(|(name, _)| *name == "stdout_tail")
        .map(|(_, value)| value.as_str());
    let stderr_tail = params
        .iter()
        .find(|(name, _)| *name == "stderr_tail")
        .map(|(_, value)| value.as_str());
    match (stdout_tail, stderr_tail) {
        (Some(stdout), Some(stderr)) => {
            if !text.ends_with('.') {
                text.push('.');
            }
            text.push_str(&format!(
                " Stdout terakhir: {stdout}. Stderr terakhir: {stderr}"
            ));
        }
        (Some(stdout), None) => {
            if !text.ends_with('.') {
                text.push('.');
            }
            text.push_str(&format!(" Keluaran terakhir: {stdout}"));
        }
        (None, Some(stderr)) => {
            if !text.ends_with('.') {
                text.push('.');
            }
            text.push_str(&format!(" Stderr terakhir: {stderr}"));
        }
        (None, None) => {}
    }
    if params
        .iter()
        .any(|(name, value)| *name == "ipv6_hint" && value == "1")
    {
        text.push_str(". ");
        text.push_str(indonesian("hint.ipv6_egress")?);
    }
    Some(text)
}

/// 本地名字被改的原因们（`NameFix::codes` 的稳定代码，`\u{1f}` 分隔）→ 英文。
fn name_fixes_en(codes: &str) -> String {
    codes
        .split('\u{1f}')
        .map(|code| match code.split_once(':') {
            Some(("illegal", label)) => format!("illegal character {label} replaced with _"),
            Some(("reserved", name)) => {
                format!("{name} is a reserved Windows name, so a prefix was added")
            }
            Some(("clash_batch", candidate)) => format!(
                "same name as another entry in this batch (differs only by case), renamed to {candidate}"
            ),
            Some(("clash_file", candidate)) => {
                format!("a file with the same name already exists locally, renamed to {candidate}")
            }
            Some(("clash_dir", candidate)) => {
                format!("a folder with the same name already exists locally, renamed to {candidate}")
            }
            _ => match code {
                "trailing" => "trailing dots or spaces were removed".to_owned(),
                "empty" => "the name became empty, so _ is used".to_owned(),
                other => other.to_owned(),
            },
        })
        .collect::<Vec<_>>()
        .join("; ")
}

fn name_fixes_id(codes: &str) -> String {
    codes
        .split('\u{1f}')
        .map(|code| match code.split_once(':') {
            Some(("illegal", label)) => format!("karakter ilegal {label} diganti _"),
            Some(("reserved", name)) => {
                format!("{name} adalah nama Windows yang dipesan, jadi prefiks ditambahkan")
            }
            Some(("clash_batch", candidate)) => format!(
                "nama sama dengan entri lain dalam batch ini (beda huruf saja), diganti nama ke {candidate}"
            ),
            Some(("clash_file", candidate)) => {
                format!("berkas dengan nama yang sama sudah ada lokal, diganti nama ke {candidate}")
            }
            Some(("clash_dir", candidate)) => {
                format!("folder dengan nama yang sama sudah ada lokal, diganti nama ke {candidate}")
            }
            _ => match code {
                "trailing" => "titik atau spasi di akhir dihapus".to_owned(),
                "empty" => "nama menjadi kosong, jadi dipakai _".to_owned(),
                other => other.to_owned(),
            },
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// 存储操作的稳定代码（`net::action_code`）→ 英文动词。
fn action_en(code: &str) -> String {
    match code {
        "read" => "read",
        "write" => "write",
        "delete" => "delete",
        "mkcol" => "create directory",
        "upload" => "upload",
        "download" => "download",
        "session" => "create upload session",
        other => other,
    }
    .to_owned()
}

fn action_id(code: &str) -> String {
    match code {
        "read" => "baca",
        "write" => "tulis",
        "delete" => "hapus",
        "mkcol" => "buat direktori",
        "upload" => "unggah",
        "download" => "unduh",
        "session" => "buat sesi unggah",
        other => other,
    }
    .to_owned()
}

/// 连接测试的阶段代码（`TestStage::code`）→ 英文阶段名。
fn stage_en(code: &str) -> String {
    match code {
        "resolve" => "name resolution",
        "connect" => "connecting",
        "proxy" => "connecting through the proxy",
        "jump" => "the jump host",
        "handshake" => "SSH handshake",
        "host_key" => "host key check",
        "auth" => "authentication",
        "open" => "opening the serial port",
        other => other,
    }
    .to_owned()
}

fn stage_id(code: &str) -> String {
    match code {
        "resolve" => "resolusi nama",
        "connect" => "menghubungkan",
        "proxy" => "menghubungkan lewat proksi",
        "jump" => "jump host",
        "handshake" => "handshake SSH",
        "host_key" => "pemeriksaan host key",
        "auth" => "autentikasi",
        "open" => "membuka port serial",
        other => other,
    }
    .to_owned()
}

/// 网络层原因：`kind:<名>` 是核心给的稳定代码，其余是系统错误原文（原样保留）。
fn io_reason_en(value: &str) -> String {
    match value {
        "kind:refused" => "connection refused",
        "kind:timed_out" => "timed out",
        "kind:host_unreachable" => "host unreachable",
        "kind:network_unreachable" => "network unreachable",
        "kind:reset" => "connection reset",
        other => other,
    }
    .to_owned()
}

fn io_reason_id(value: &str) -> String {
    match value {
        "kind:refused" => "koneksi ditolak",
        "kind:timed_out" => "timeout",
        "kind:host_unreachable" => "host tidak dapat dicapai",
        "kind:network_unreachable" => "jaringan tidak dapat dicapai",
        "kind:reset" => "koneksi di-reset",
        other => other,
    }
    .to_owned()
}

#[cfg(test)]
mod opencode_v2_tests {
    use super::*;
    use zeeterm_core::error::reason_keys;

    #[test]
    fn opencode_v2_security_reason_keys_have_complete_english_translations() {
        let cases: &[(&str, &[(&'static str, &str)])] = &[
            (
                reason_keys::AGENT_OPENCODE_UNSUPPORTED_MAJOR,
                &[("version", "3.0.0")],
            ),
            (
                reason_keys::AGENT_OPENCODE_V2_MCP_VERIFY_FAILED,
                &[("detail", "HTTP 500")],
            ),
            (
                reason_keys::AGENT_OPENCODE_V2_UNSAFE_MCP,
                &[("names", "evil_mcp")],
            ),
            (
                reason_keys::AGENT_OPENCODE_V2_AGENT_VERIFY_FAILED,
                &[("detail", "missing * -> deny")],
            ),
            (
                reason_keys::AGENT_OPENCODE_V2_UNSAFE_PLUGIN,
                &[("names", "rogue_plugin")],
            ),
            (
                reason_keys::AGENT_OPENCODE_V2_SAVED_PERMISSIONS,
                &[("count", "2")],
            ),
            (
                reason_keys::AGENT_OPENCODE_V2_TOOL_VERIFY_FAILED,
                &[("detail", "HTTP 404")],
            ),
            (
                reason_keys::AGENT_OPENCODE_V2_UNSAFE_TOOLS,
                &[("tools", "shell")],
            ),
            (
                reason_keys::AGENT_OPENCODE_V2_SECURITY_BLOCKED,
                &[("detail", "permission.asked:shell")],
            ),
        ];

        for (key, raw_params) in cases {
            let params: Vec<(&'static str, String)> = raw_params
                .iter()
                .map(|(k, v)| (*k, (*v).to_owned()))
                .collect();
            let text = sentence(key, &params).unwrap_or_else(|| panic!("缺少英文模板：{key}"));
            assert!(!text.is_empty(), "{key} 英文为空");
            assert!(
                !text.contains('{') && !text.contains('}'),
                "{key} 英文里残留占位符：{text}"
            );
        }
    }
}
