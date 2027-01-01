# Reporting a security problem

Please report it privately, not in an issue or a pull request, because
anyone can read those.

On elrio's GitHub page, open **Security**, then **Report a vulnerability**.
Only elrio's maintainers can see what you write there.

It helps to say:

- what someone could do with it, for example "a person who isn't in a project
  can read its runs",
- the steps to see it happen,
- your version, from `elrio --version`, and whether elrio runs on a laptop or
  on AWS.

Please test only on your own copy of elrio, never on someone else's.

## What to know before you put elrio on the internet

elrio has not had an independent security review yet. Until it has, let only
the internet addresses you list reach your server, and require logins.

If you can't use a list, `elrio cloud` on AWS can open the address to everyone
who signs in. AWS's own load balancer then checks the sign-in, with an
authenticator app, before a request reaches elrio. So someone without an
account can't try out faults in elrio itself.

## Which versions get fixes

The newest [release](https://github.com/elrio-io/elrio/releases). There are no
fixes for older ones, so the way to get a fix is to upgrade.
