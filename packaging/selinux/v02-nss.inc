# Stock EL NSS looks up the public memory-cache pathname before local files.
optional {
    require { type isgd_t, sssd_var_lib_t, sssd_public_t; }
    allow isgd_t { sssd_var_lib_t sssd_public_t }:dir search;
}
