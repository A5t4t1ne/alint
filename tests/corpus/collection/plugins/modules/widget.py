#!/usr/bin/python
# A module whose EXAMPLES ansible-lint lints as YAML.

DOCUMENTATION = r"""
module: widget
short_description: A widget
description: A widget for the corpus.
author: Someone (@someone)
options:
  name:
    description: Its name.
    type: str
"""

EXAMPLES = r"""
- name: Make a widget  #no space
  acme.corpus.widget:
    name: one
"""

RETURN = r"""
"""


def main():
    pass


if __name__ == "__main__":
    main()
