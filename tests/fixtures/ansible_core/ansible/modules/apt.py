# Test fixture for alint, not ansible-core: a minimal stand-in module
# whose DOCUMENTATION declares only the options alint's tests rely on.

DOCUMENTATION = r'''
module: apt
options:
  name:
    type: list
    aliases: [package, pkg]
  state:
    type: str
    choices: [absent, build-dep, latest, present, fixed]
  update_cache:
    type: bool
    aliases: [update-cache]
  upgrade:
    type: str
    choices: [dist, full, 'no', safe, 'yes']
  install_recommends:
    type: bool
  only_upgrade:
    type: bool
  auto_install_module_deps:
    type: bool
  cache_valid_time:
    type: int
'''


def main():
    pass
